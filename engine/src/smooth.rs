// SPDX-License-Identifier: GPL-3.0-only

//! Keeps a slowed down video smooth: between two of its pictures come others, blended from both. It is the last step before
//! the screen, so everything else is still done once for every picture of the video.

use std::{
    ffi::c_void,
    mem::transmute,
    ops::ControlFlow,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicI32, Ordering},
    },
};

use gst::{glib, subclass::prelude::*};
use gst_gl::{
    GLMemory, GLSLProfile, GLSLStage, GLSLVersion, GLShader,
    gst_base::{
        self,
        subclass::{
            BaseTransformMode,
            base_transform::{GenerateOutputSuccess, InputBuffer, PrepareOutputBufferSuccess},
            prelude::*,
        },
    },
    prelude::*,
    subclass::{GLFilterMode, prelude::*},
};

/// With fewer pictures a second than this, a slowed down video gets more of them.
const ENOUGH: f64 = 50.0;

const BLEND: &str = "
#ifdef GL_ES
precision mediump float;
#endif
varying vec2 v_texcoord;
uniform sampler2D tex, before;
uniform float part;
void main() {
    gl_FragColor = mix(texture2D(before, v_texcoord), texture2D(tex, v_texcoord), part);
}";

/// How many pictures are shown for one that lasts `time` seconds of the video. `most` is the limit for a second.
fn pictures(time: f64, speed: f64, most: i32) -> u32 {
    if speed >= 1.0 || time <= 0.0 {
        return 1;
    }
    let now = speed / time;
    let allowed = (f64::from(most) / now + 0.01).floor();
    (ENOUGH / now).ceil().min(allowed).max(1.0) as u32
}

/// Every picture holds on to the ones that it was made of, up to the one from the decoder. That is for drawing with several
/// contexts. A film has only one, which does everything in order, so they are free as soon as this one is drawn.
fn alone(picture: &mut gst::Buffer) {
    picture.make_mut().foreach_meta_mut(|mut meta| {
        let made_of = meta.downcast_ref::<gst::ParentBufferMeta>().is_some();
        ControlFlow::Continue(if made_of {
            gst::buffer::BufferMetaForeachAction::Remove
        } else {
            gst::buffer::BufferMetaForeachAction::Keep
        })
    });
}

glib::wrapper! {
    pub struct Smooth(ObjectSubclass<Step>)
        @extends gst_gl::GLFilter, gst_gl::GLBaseFilter, gst_base::BaseTransform, gst::Element, gst::Object;
}

impl Smooth {
    pub fn new(most: i32) -> Self {
        let new: Self = glib::Object::new();
        new.limit(most);
        new
    }

    /// The most pictures in a second
    pub fn limit(&self, most: i32) {
        self.imp().most.store(most, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Pictures {
    before: Option<gst::Buffer>,
    now: Option<gst::Buffer>,
    /// So many are shown for `now`, and so many of them already were.
    all: u32,
    shown: u32,
}

#[derive(Default)]
pub struct Step {
    most: AtomicI32,
    pictures: Mutex<Pictures>,
    /// The texture of the picture before, and how much of the new one is in the blend
    blend: Mutex<(u32, f32)>,
    shader: Mutex<Option<GLShader>>,
}

#[glib::object_subclass]
impl ObjectSubclass for Step {
    const NAME: &'static str = "KosmicEngineSmooth";
    type Type = Smooth;
    type ParentType = gst_gl::GLFilter;
}

impl ObjectImpl for Step {}
impl GstObjectImpl for Step {}

impl ElementImpl for Step {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static ABOUT: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Smooth slow motion",
                "Filter/Effect/Video",
                "Blends pictures in between when a video is slowed down",
                "KosmicEngine",
            )
        });
        Some(&*ABOUT)
    }
}

impl BaseTransformImpl for Step {
    const MODE: BaseTransformMode = BaseTransformMode::NeverInPlace;
    const PASSTHROUGH_ON_SAME_CAPS: bool = false;
    const TRANSFORM_IP_ON_PASSTHROUGH: bool = false;

    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        *self.pictures.lock().unwrap() = Pictures::default();
        self.parent_stop()
    }

    fn sink_event(&self, event: gst::Event) -> bool {
        // What comes next has nothing to do with what was before.
        if matches!(event.view(), gst::EventView::FlushStop(_)) {
            *self.pictures.lock().unwrap() = Pictures::default();
        }
        self.parent_sink_event(event)
    }

    fn submit_input_buffer(
        &self,
        is_discont: bool,
        inbuf: gst::Buffer,
    ) -> Result<gst::FlowSuccess, gst::FlowError> {
        let done = self.parent_submit_input_buffer(is_discont, inbuf)?;
        if let Some(mut new) = self.take_queued_buffer() {
            let mut pictures = self.pictures.lock().unwrap();
            let time = new.duration().map_or(0.0, gst::ClockTime::seconds_f64);
            let most = self.most.load(Ordering::Relaxed);
            pictures.all = self::pictures(time, self.obj().segment().rate(), most);
            if pictures.all > 1 {
                alone(&mut new);
            }
            pictures.before = pictures.now.replace(new);
            pictures.shown = 0;
        }
        Ok(done)
    }

    /// GStreamer asks until there is nothing more.
    fn generate_output(&self) -> Result<GenerateOutputSuccess, gst::FlowError> {
        let mut pictures = self.pictures.lock().unwrap();
        let (all, shown) = (pictures.all, pictures.shown);
        if shown >= all {
            return Ok(GenerateOutputSuccess::NoOutput);
        }
        pictures.shown += 1;
        if all == 1 {
            // Nothing is kept, so a video at its normal speed costs nothing here.
            let now = pictures.now.take();
            return Ok(now.map_or(
                GenerateOutputSuccess::NoOutput,
                GenerateOutputSuccess::Buffer,
            ));
        }
        let now = pictures.now.clone().ok_or(gst::FlowError::Error)?;
        let before = pictures.before.clone();
        drop(pictures);

        let part = (shown + 1) as f32 / all as f32;
        let mut new = match before {
            Some(before) if part < 1.0 => self.blended(&before, &now, part)?,
            _ => now.clone(),
        };
        let time = now.duration().unwrap_or_default() / u64::from(all);
        let buffer = new.make_mut();
        buffer.set_pts(now.pts().map(|pts| pts + time * u64::from(shown)));
        buffer.set_duration(time);
        Ok(GenerateOutputSuccess::Buffer(new))
    }
}

impl Step {
    fn blended(
        &self,
        before: &gst::Buffer,
        now: &gst::Buffer,
        part: f32,
    ) -> Result<gst::Buffer, gst::FlowError> {
        let texture = (before.peek_memory(0).downcast_memory_ref::<GLMemory>())
            .ok_or(gst::FlowError::Error)?
            .texture_id();
        *self.blend.lock().unwrap() = (texture, part);
        let new = self.prepare_output_buffer(InputBuffer::Readable(now))?;
        let PrepareOutputBufferSuccess::Buffer(mut new) = new else {
            return Err(gst::FlowError::Error);
        };
        self.transform(now, new.get_mut().ok_or(gst::FlowError::Error)?)?;
        alone(&mut new);
        Ok(new)
    }

    fn shader(&self) -> Result<GLShader, glib::Error> {
        let mut shader = self.shader.lock().unwrap();
        if let Some(shader) = &*shader {
            return Ok(shader.clone());
        }
        let context = GLBaseFilterExt::context(&*self.obj()).expect("it is drawing");
        let new = GLShader::new(&context);
        new.compile_attach_stage(&GLSLStage::new_default_vertex(&context))?;
        new.compile_attach_stage(&GLSLStage::with_string(
            &context,
            0x8B30, // GL_FRAGMENT_SHADER
            GLSLVersion::None,
            GLSLProfile::ES | GLSLProfile::COMPATIBILITY,
            BLEND,
        ))?;
        new.link()?;
        Ok(shader.insert(new).clone())
    }
}

impl GLBaseFilterImpl for Step {
    fn gl_stop(&self) {
        *self.shader.lock().unwrap() = None;
        self.parent_gl_stop();
    }
}

impl GLFilterImpl for Step {
    const MODE: GLFilterMode = GLFilterMode::Texture;

    fn filter_texture(&self, now: &GLMemory, new: &GLMemory) -> Result<(), gst::LoggableError> {
        let failed = |why: &str| gst::loggable_error!(gst::CAT_RUST, "{why}");
        let shader = self.shader().map_err(|err| failed(err.message()))?;
        let context = GLBaseFilterExt::context(&*self.obj()).ok_or_else(|| failed("no OpenGL"))?;
        let (before, part) = *self.blend.lock().unwrap();
        let (active, bind) = (
            context.proc_address("glActiveTexture"),
            context.proc_address("glBindTexture"),
        );
        if active == 0 || bind == 0 {
            return Err(failed("OpenGL has no textures"));
        }
        // SAFETY: that is how OpenGL defines them, and this is the thread that draws.
        unsafe {
            let active = transmute::<*const c_void, extern "system" fn(u32)>(active as _);
            let bind = transmute::<*const c_void, extern "system" fn(u32, u32)>(bind as _);
            active(0x84C2); // GL_TEXTURE2, because GStreamer takes 1 for `now`
            bind(0x0DE1, before); // GL_TEXTURE_2D
        }
        shader.use_();
        shader.set_uniform_1i("before", 2);
        shader.set_uniform_1f("part", part);
        self.obj().render_to_target_with_shader(now, new, &shader);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slow_videos_get_more_pictures() {
        let sixty = 1.0 / 60.0;
        let all = [1.0, 2.0, 0.9, 0.5, 0.25].map(|speed| pictures(sixty, speed, i32::MAX));
        assert_eq!(all, [1, 1, 1, 2, 4]);
        assert_eq!(pictures(1.0 / 24.0, 1.0, i32::MAX), 1); // as it was made
        assert_eq!(pictures(1.0 / 30.0, 0.5, i32::MAX), 4);
        // Never more than allowed
        assert_eq!(pictures(sixty, 0.25, 30), 2);
        assert_eq!(pictures(sixty, 0.5, 30), 1);
        assert_eq!(pictures(0.0, 0.5, 60), 1); // unknown
    }
}
