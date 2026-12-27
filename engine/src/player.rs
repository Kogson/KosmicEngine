// SPDX-License-Identifier: GPL-3.0-only

//! Plays one video on one screen, on the graphics card from beginning to end.

use std::{
    ffi::c_void,
    fs::File,
    io::{BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::prelude::*;
use gst_gl::prelude::*;
use gst_gl_wayland::GLDisplayWayland;
use image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder};
use wayland_client::{Connection, Proxy};

use crate::screen::Target;

/// Cuts the video to the shape of the screen and makes it as see-through as asked.
const SHADER: &str = "
#ifdef GL_ES
precision mediump float;
#endif
varying vec2 v_texcoord;
uniform sampler2D tex;
uniform float fade;
uniform float cx;
uniform float cy;
void main() {
    vec2 c = (v_texcoord - 0.5) * vec2(cx, cy) + 0.5;
    gl_FragColor = vec4(texture2D(tex, c).rgb, 1.0) * fade;
}";

/// The part of the video that is seen, as a fraction of its width and height: it fills the screen, the rest is cut off.
pub fn crop(video: (u32, u32), screen: (u32, u32)) -> (f32, f32) {
    let shape = |(width, height): (u32, u32)| f64::from(width.max(1)) / f64::from(height.max(1));
    let (video, screen) = (shape(video), shape(screen));
    (
        (screen / video).min(1.0) as f32,
        (video / screen).min(1.0) as f32,
    )
}

/// What the shader of one screen needs to know.
struct Look {
    shader: gst::Element,
    crop: (f32, f32),
    fade: f32,
}

impl Look {
    fn set(&self) {
        let uniforms = gst::Structure::builder("uniforms")
            .field("fade", self.fade)
            .field("cx", self.crop.0)
            .field("cy", self.crop.1)
            .build();
        self.shader.set_property("uniforms", uniforms);
    }
}

/// The desktop, the way GStreamer wants it. There must be only one: when one ends, it ends the drawing of all others.
///
/// # Safety
/// It and everything that uses it have to be gone before the connection.
pub unsafe fn display(desktop: &Connection) -> Result<GLDisplayWayland> {
    unsafe { GLDisplayWayland::with_display(desktop.backend().display_ptr() as usize) }
        .context("GStreamer can't use this desktop")
}

/// Don't wait until the screen wants the next picture. One that sleeps or is gone never does, and stopping the player
/// would wait for it forever. The pictures come at the pace of the video anyway.
fn never_wait(sink: &gst::Element) -> Result<()> {
    let context = (sink.property::<Option<gst_gl::GLContext>>("context"))
        .context("The video is not drawn with OpenGL")?;
    let (send, result) = mpsc::channel();
    context.thread_add(move |context| {
        let display = context.proc_address("eglGetCurrentDisplay");
        let interval = context.proc_address("eglSwapInterval");
        let done = display != 0 && interval != 0 && {
            // SAFETY: that is how EGL defines them, and this is the thread that draws.
            unsafe {
                let display: extern "C" fn() -> *mut c_void = std::mem::transmute(display);
                let interval: extern "C" fn(*mut c_void, i32) -> u32 =
                    std::mem::transmute(interval);
                interval(display(), 0) != 0
            }
        };
        let _ = send.send(done);
    });
    ensure!(
        result.recv()?,
        "The screen can't be drawn on without waiting"
    );
    Ok(())
}

/// Every screen has one of its own. A screen that is switched off holds up its player, and must not stop the others.
/// Sharing one decoder with a `tee` takes twice as much of the processor anyway.
pub struct Player {
    pipeline: gst::Pipeline,
    look: Arc<Mutex<Look>>,
    failed: Arc<AtomicBool>,
    looping: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts it see-through, `fade` brings it in. `bell` rings if it breaks later on.
    pub fn start(
        file: &Path,
        target: &Target,
        display: &GLDisplayWayland,
        bell: UnixStream,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::new();
        let (look, sink) = fill(&pipeline, file, target)?;

        let bus = pipeline.bus().context("The pipeline has no bus")?;
        let display = display.clone();
        bus.set_sync_handler(move |_, message| {
            if let gst::MessageView::NeedContext(need) = message.view()
                && need.context_type() == *gst_gl::GL_DISPLAY_CONTEXT_TYPE
                && let Some(asks) = message
                    .src()
                    .and_then(|src| src.downcast_ref::<gst::Element>())
            {
                let context = gst::Context::new(need.context_type(), true);
                context.set_gl_display(&display);
                asks.set_context(&context);
            }
            gst::BusSyncReply::Pass
        });

        let failed = Arc::new(AtomicBool::new(false));
        let mut player = Self {
            pipeline,
            look,
            failed,
            looping: None,
        };
        wait_for_picture(&player.pipeline, &bus)?;
        never_wait(&sink)?;
        repeat(&player.pipeline, gst::SeekFlags::FLUSH)
            .map_err(|_| anyhow!("It can't be played in a loop"))?;
        player.looping = Some(player.keep_going(bus, bell));
        player.pipeline.set_state(gst::State::Playing)?;
        Ok(player)
    }

    fn keep_going(&self, bus: gst::Bus, mut bell: UnixStream) -> JoinHandle<()> {
        let (pipeline, failed) = (self.pipeline.clone(), self.failed.clone());
        std::thread::spawn(move || {
            for message in bus.iter_timed(gst::ClockTime::NONE) {
                let again = match message.view() {
                    gst::MessageView::SegmentDone(_) => {
                        repeat(&pipeline, gst::SeekFlags::empty()).is_ok()
                    }
                    gst::MessageView::Eos(_) => repeat(&pipeline, gst::SeekFlags::FLUSH).is_ok(),
                    gst::MessageView::Error(err) => {
                        eprintln!("The wallpaper stopped: {}", err.error());
                        false
                    }
                    gst::MessageView::Application(_) => return,
                    _ => true,
                };
                if !again {
                    failed.store(true, Ordering::Relaxed);
                    let _ = bell.write_all(&[1]);
                    return;
                }
            }
        })
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn pause(&self, on: bool) {
        let state = if on {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        let _ = self.pipeline.set_state(state);
    }

    /// 0 is see-through, 1 hides what is behind it
    pub fn fade(&self, visible: f32) {
        let mut look = self.look.lock().unwrap();
        look.fade = visible;
        look.set();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(looping) = self.looping.take() {
            let quit = gst::message::Application::new(gst::Structure::new_empty("quit"));
            if self.pipeline.post_message(quit).is_ok() {
                let _ = looping.join();
            }
        }
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// From the start. With SEGMENT, GStreamer says when the video is over instead of stopping, so it goes on without a gap.
fn repeat(pipeline: &gst::Pipeline, flags: gst::SeekFlags) -> Result<(), gst::glib::BoolError> {
    pipeline.seek(
        1.0,
        flags | gst::SeekFlags::SEGMENT,
        gst::SeekType::Set,
        gst::ClockTime::ZERO,
        gst::SeekType::None,
        gst::ClockTime::NONE,
    )
}

/// Saves one picture of a wallpaper, from a quarter into it if it is a video. Tells whether it moves.
pub fn picture(file: &Path, to: &Path) -> Result<bool> {
    gst::init()?;
    let source = source(file)?;
    let convert = gst::ElementFactory::make("videoconvert").build()?;
    let sink = gst::ElementFactory::make("fakesink").build()?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&source, &convert, &sink])?;
    // From the normal memory, not from the graphics card's
    convert.link_filtered(&sink, &"video/x-raw".parse()?)?;
    join(
        &source,
        convert
            .static_pad("sink")
            .context("videoconvert has no sink")?,
    );
    let bus = pipeline.bus().context("The pipeline has no bus")?;
    let taken = (|| {
        wait_for_picture(&pipeline, &bus)?;
        // A picture has no length, and a gif with a single picture becomes a video of 100 ms.
        let length = (pipeline.query_duration::<gst::ClockTime>())
            .filter(|length| *length > gst::ClockTime::from_mseconds(100));
        if let Some(length) = length {
            let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT;
            if pipeline.seek_simple(flags, length / 4).is_ok() {
                wait_for_picture(&pipeline, &bus)?;
            }
        }
        let sample = (sink.property::<Option<gst::Sample>>("last-sample"))
            .context("There is no picture in it")?;
        let jpeg = gst::Caps::new_empty_simple("image/jpeg");
        let jpeg =
            gst_video::convert_sample(&sample, &jpeg, Some(gst::ClockTime::from_seconds(10)))?;
        let jpeg = jpeg
            .buffer()
            .context("There is no picture in it")?
            .map_readable()?;
        std::fs::write(to, &jpeg)?;
        Ok(length.is_some())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    taken
}

/// Makes a video of a gif, because GStreamer can't read moving gifs. It is also less work to play.
pub fn film(gif: &Path, to: &Path) -> Result<()> {
    gst::init()?;
    let gif = GifDecoder::new(BufReader::new(File::open(gif)?))?;
    let (width, height) = gif.dimensions();
    let pipeline = gst::parse::launch(
        "appsrc name=source format=time ! videoconvert \
         ! vp8enc deadline=1 cpu-used=4 threads=4 target-bitrate=20000000 max-quantizer=24 \
         ! webmmux ! filesink name=sink",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| anyhow!("There is no pipeline"))?;
    let source = (pipeline.by_name("source"))
        .and_then(|source| source.downcast::<gst_app::AppSrc>().ok())
        .context("The pipeline has no source")?;
    source.set_caps(Some(
        &gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", i32::try_from(width)?)
            .field("height", i32::try_from(height)?)
            .field("framerate", gst::Fraction::new(0, 1)) // every picture says itself how long it stays
            .build(),
    ));
    (pipeline
        .by_name("sink")
        .context("The pipeline has no sink")?)
    .set_property("location", to);
    let bus = pipeline.bus().context("The pipeline has no bus")?;

    let made = (|| {
        pipeline.set_state(gst::State::Playing)?;
        let mut time = gst::ClockTime::ZERO;
        for frame in gif.into_frames() {
            // The end of a damaged gif is missing, what came before is still good.
            let Ok(frame) = frame else { break };
            let long = match Duration::from(frame.delay()) {
                // Like the browsers do it: such gifs were never meant to be that fast.
                short if short <= Duration::from_millis(10) => gst::ClockTime::from_mseconds(100),
                long => gst::ClockTime::try_from(long)?,
            };
            let mut buffer = gst::Buffer::from_mut_slice(frame.into_buffer().into_raw());
            if let Some(buffer) = buffer.get_mut() {
                buffer.set_pts(time);
                buffer.set_duration(long);
            }
            time += long;
            // Not the whole gif into the memory at once
            while source.current_level_buffers() > 4 {
                if let Some(message) = bus.timed_pop_filtered(
                    gst::ClockTime::from_mseconds(5),
                    &[gst::MessageType::Error],
                ) && let gst::MessageView::Error(err) = message.view()
                {
                    bail!("{}", err.error());
                }
            }
            source.push_buffer(buffer)?;
        }
        ensure!(!time.is_zero(), "There is no picture in it");
        source.end_of_stream()?;
        let end = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(60),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        match end.as_ref().map(|message| message.view()) {
            Some(gst::MessageView::Eos(_)) => Ok(()),
            Some(gst::MessageView::Error(err)) => bail!("{}", err.error()),
            _ => bail!("It takes too long"),
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    made
}

/// Until there is something to show, or it is clear that there never will be
fn wait_for_picture(pipeline: &gst::Pipeline, bus: &gst::Bus) -> Result<()> {
    let _ = pipeline.set_state(gst::State::Paused); // if that fails, the reason comes over the bus
    let ready = bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(10),
        &[gst::MessageType::AsyncDone, gst::MessageType::Error],
    );
    match ready.as_ref().map(|message| message.view()) {
        Some(gst::MessageView::AsyncDone(_)) => Ok(()),
        Some(gst::MessageView::Error(err)) => bail!("{}", err.error()),
        _ => bail!("It does not start"),
    }
}

/// Opens and decodes the file. The pictures may stay on the graphics card.
fn source(file: &Path) -> Result<gst::Element> {
    let source = gst::ElementFactory::make("uridecodebin3")
        .property(
            "uri",
            gst::glib::filename_to_uri(std::path::absolute(file)?, None)?,
        )
        .property("caps", "video/x-raw(ANY)".parse::<gst::Caps>()?)
        .build()?;
    // Only the picture gets decoded, wallpapers are silent.
    source.connect("select-stream", false, |values| {
        let stream = values.get(2)?.get::<gst::Stream>().ok()?;
        Some(i32::from(stream.stream_type().contains(gst::StreamType::VIDEO)).to_value())
    });
    Ok(source)
}

/// The source only knows what is in the file once it runs.
fn join(source: &gst::Element, to: gst::Pad) {
    source.connect_pad_added(move |_, pad| {
        if pad.name().starts_with("video") && !to.is_linked() {
            let _ = pad.link(&to);
        }
    });
}

/// From the file to the screen
fn fill(
    pipeline: &gst::Pipeline,
    file: &Path,
    target: &Target,
) -> Result<(Arc<Mutex<Look>>, gst::Element)> {
    let source = source(file)?;
    let make = |name: &str| gst::ElementFactory::make(name).build();
    let (upload, convert) = (make("glupload")?, make("glcolorconvert")?);
    let shader = make("glshader")?;
    shader.set_property("fragment", SHADER);
    let sink = make("glimagesinkelement")?;
    sink.set_property("ignore-alpha", false);
    sink.set_property("force-aspect-ratio", false); // the shader fits it already
    pipeline.add_many([&source, &upload, &convert, &shader, &sink])?;
    gst::Element::link_many([&upload, &convert, &shader, &sink])?;
    let entry = upload.static_pad("sink").context("glupload has no sink")?;
    join(&source, entry.clone());

    // shortcut: a scaled screen gets as many pixels as its size in the units of the desktop, so 4K at 200 % looks like
    // 1080p. Draw with an own EGL surface instead of glimagesink's when people ask for more.
    let overlay = (sink.dynamic_cast_ref::<gst_video::VideoOverlay>())
        .context("glimagesink can't draw into the desktop")?;
    let (width, height) = target.size;
    // SAFETY: the surface belongs to the connection that GStreamer gets, and `Screen` keeps it until the player is gone.
    unsafe { overlay.set_window_handle(target.surface.id().as_ptr() as usize) };
    overlay.set_render_rectangle(0, 0, width as i32, height as i32)?;

    let look = Arc::new(Mutex::new(Look {
        shader: shader.clone(),
        crop: (1.0, 1.0),
        fade: 0.0,
    }));
    look.lock().unwrap().set();
    // The size of the video is only known once it runs.
    let (known, screen) = (look.clone(), target.size);
    entry.connect_caps_notify(move |pad| {
        let Some(caps) = pad.current_caps() else {
            return;
        };
        let Some(caps) = caps.structure(0) else {
            return;
        };
        let (Ok(width), Ok(height)) = (caps.get::<i32>("width"), caps.get::<i32>("height")) else {
            return;
        };
        let stretch = (caps.get::<gst::Fraction>("pixel-aspect-ratio")).map_or(1.0, |ratio| {
            f64::from(ratio.numer()) / f64::from(ratio.denom())
        });
        let mut look = known.lock().unwrap();
        look.crop = crop(((f64::from(width) * stretch) as u32, height as u32), screen);
        look.set();
    });
    Ok((look, sink))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_screen_and_cuts_off_the_rest() {
        assert_eq!(crop((2560, 1440), (2560, 1440)), (1.0, 1.0));
        assert_eq!(crop((3440, 1440), (2560, 1440)), (2560.0 / 3440.0, 1.0)); // too wide
        assert_eq!(crop((1080, 1920), (1920, 1080)), (1.0, 0.31640625)); // a phone video
    }

    #[test]
    fn a_gif_becomes_a_video() {
        let folder = std::env::temp_dir().join(format!("kosmicengine-gif-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (gif, video, jpg) = (
            folder.join("a.gif"),
            folder.join("a.webm"),
            folder.join("a.jpg"),
        );
        // red for 100 ms, then blue for 900 ms. The size is odd on purpose.
        let mut frames = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
        for (color, time) in [([200, 0, 0, 255], 100), ([0, 0, 200, 255], 900)] {
            let picture = image::RgbaImage::from_pixel(65, 33, image::Rgba(color));
            let time = image::Delay::from_numer_denom_ms(time, 1);
            frames
                .encode_frame(image::Frame::from_parts(picture, 0, 0, time))
                .unwrap();
        }
        drop(frames);

        let made = film(&gif, &video).and_then(|()| {
            let moving = picture(&video, &jpg)?;
            let length = {
                let pipeline = gst::Pipeline::new();
                let source = source(&video)?;
                let sink = gst::ElementFactory::make("fakesink").build()?;
                pipeline.add_many([&source, &sink])?;
                join(&source, sink.static_pad("sink").unwrap());
                wait_for_picture(&pipeline, &pipeline.bus().unwrap())?;
                let length = pipeline.query_duration::<gst::ClockTime>();
                pipeline.set_state(gst::State::Null)?;
                length
            };
            Ok((moving, length, std::fs::read(&jpg)?.len()))
        });
        std::fs::remove_dir_all(&folder).unwrap();
        let (moving, length, size) = made.unwrap();
        assert!(moving);
        assert_eq!(length.unwrap().mseconds(), 1000);
        assert!(size > 0);
    }
}
