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
use kosmicengine::{Fit, Graphics, Look, Wallpaper};
use wayland_client::{Connection, Proxy};

use crate::screen::Target;

/// The start of every shader
const HEAD: &str = "
#ifdef GL_ES
precision highp float;
#endif
varying vec2 v_texcoord;
uniform sampler2D tex;
";

/// Picks the seen part, changes its colors and makes it as see-through as asked. `glshader` sets `time` itself, and would
/// also set `width` and `height`.
const SHADER: &str = "
uniform float fade, time;
uniform float seen_x, seen_y, x, y, pixels_x, pixels_y;
uniform float mirror, pixelated;
uniform float brightness, contrast, gamma, saturation, hue, warmth;
uniform float sharpness, vignette, grain;
vec3 at(vec2 place) { return texture2D(tex, place).rgb; }
void main() {
    vec2 seen = vec2(seen_x, seen_y), size = vec2(pixels_x, pixels_y);
    vec2 place = v_texcoord * seen + vec2(x, y) * (1.0 - seen);
    bool outside = any(lessThan(place, vec2(0.0))) || any(greaterThan(place, vec2(1.0)));
    if (mirror > 0.5) place.x = 1.0 - place.x;
    if (pixelated > 0.5) place = (floor(place * size) + 0.5) / size;
    vec3 color = at(place);
    if (sharpness > 0.0) {
        vec2 right = vec2(1.0 / pixels_x, 0.0), down = vec2(0.0, 1.0 / pixels_y);
        vec3 around = at(place + right) + at(place - right) + at(place + down) + at(place - down);
        color += (color * 4.0 - around) * sharpness;
    }
    color = (color * brightness - 0.5) * contrast + 0.5;
    color = pow(clamp(color, 0.0, 1.0), vec3(1.0 / gamma));
    color = mix(vec3(dot(color, vec3(0.2126, 0.7152, 0.0722))), color, saturation);
    if (hue > 0.0) {
        // Around the line of all grays
        float turn = hue * 6.2831853;
        vec3 gray = vec3(0.57735027);
        color = color * cos(turn) + cross(gray, color) * sin(turn) + gray * dot(gray, color) * (1.0 - cos(turn));
    }
    color *= vec3(1.0 + 0.3 * warmth, 1.0, 1.0 - 0.3 * warmth);
    vec2 middle = v_texcoord - 0.5;
    color *= 1.0 - vignette * smoothstep(0.1, 0.5, dot(middle, middle));
    if (grain > 0.0) {
        vec3 noise = fract((gl_FragCoord.xyx + fract(time) * 61.0) * 0.1031);
        noise += dot(noise, noise.yzx + 33.33);
        color += (fract((noise.x + noise.y) * noise.z) - 0.5) * 0.3 * grain;
    }
    if (outside) color = vec3(0.0);
    gl_FragColor = vec4(clamp(color, 0.0, 1.0), 1.0) * fade;
}";

/// Makes it smaller without losing small bright things like stars, which would flicker.
const SHRINK: &str = "
uniform float step_x, step_y;
void main() {
    vec3 sum = vec3(0.0);
    for (int i = 0; i < 16; i++) {
        vec2 place = vec2(mod(float(i), 4.0), floor(float(i) / 4.0)) - 1.5;
        sum += texture2D(tex, v_texcoord + place * vec2(step_x, step_y)).rgb;
    }
    gl_FragColor = vec4(sum / 16.0, 1.0);
}";

/// Blurs in one direction.
const BLUR: &str = "
uniform float step_x, step_y;
void main() {
    vec3 sum = vec3(0.0);
    float all = 0.0;
    for (int i = -12; i <= 12; i++) {
        float far = float(i) / 4.0; // the outermost ones are 3 standard deviations away
        float weight = exp(-0.5 * far * far);
        sum += texture2D(tex, v_texcoord + float(i) * vec2(step_x, step_y)).rgb * weight;
        all += weight;
    }
    gl_FragColor = vec4(sum / all, 1.0);
}";
/// How far the strongest blur reaches, as a part of the picture's height
const BLUR_REACH: f32 = 0.06;
/// The blur is made in a picture this much smaller than the screen.
const BLUR_SHRINKS: u32 = 4;

/// The part of the video that is seen, as a fraction of its width and height. More than 1 leaves a gap next to it.
fn seen(video: (u32, u32), screen: (u32, u32), look: &Look) -> (f32, f32) {
    let shape = |(width, height): (u32, u32)| width.max(1) as f32 / height.max(1) as f32;
    let wider = shape(screen) / shape(video);
    let (width, height) = match look.fit {
        Fit::Fill => (wider.min(1.0), wider.recip().min(1.0)),
        Fit::Whole => (wider.max(1.0), wider.recip().max(1.0)),
        Fit::Stretch => (1.0, 1.0),
    };
    (width / look.zoom, height / look.zoom)
}

/// What the shaders of one screen need to know.
struct Paint {
    shader: gst::Element,
    /// Shrinks it, and blurs it to the side and downwards. Empty without a blur.
    blur: Vec<gst::Element>,
    /// With square pixels
    video: (u32, u32),
    /// The pixels that the last shader gets
    pixels: (u32, u32),
    screen: (u32, u32),
    look: Look,
    fade: f32,
}

impl Paint {
    fn set(&self) {
        let look = &self.look;
        let (seen_x, seen_y) = seen(self.video, self.screen, look);
        let on = |on: bool| if on { 1.0_f32 } else { 0.0 };
        let uniforms = gst::Structure::builder("uniforms")
            .field("fade", self.fade)
            .field("seen_x", seen_x)
            .field("seen_y", seen_y)
            .field("x", look.x)
            .field("y", look.y)
            .field("pixels_x", self.pixels.0 as f32)
            .field("pixels_y", self.pixels.1 as f32)
            .field("mirror", on(look.mirror))
            .field("pixelated", on(look.pixelated))
            .field("brightness", look.brightness)
            .field("contrast", look.contrast)
            .field("gamma", look.gamma)
            .field("saturation", look.saturation)
            .field("hue", look.hue)
            .field("warmth", look.warmth)
            .field("sharpness", look.sharpness)
            .field("vignette", look.vignette)
            .field("grain", look.grain)
            .build();
        self.shader.set_property("uniforms", uniforms);

        let down = look.blur * BLUR_REACH / 12.0;
        let side = down * self.video.1 as f32 / self.video.0 as f32;
        // A quarter of a pixel in the smaller picture
        let small = |pixels: u32| 0.25 / pixels as f32;
        let steps = [
            (small(self.pixels.0), small(self.pixels.1)),
            (side, 0.0),
            (0.0, down),
        ];
        for (shader, (step_x, step_y)) in self.blur.iter().zip(steps) {
            let uniforms = gst::Structure::builder("uniforms")
                .field("step_x", step_x)
                .field("step_y", step_y)
                .build();
            shader.set_property("uniforms", uniforms);
        }
    }
}

/// Whether the graphics card's decoders may be used. GStreamer takes the one with the highest rank.
pub fn decode_with(processor: bool, ranks: &mut Vec<(gst::ElementFactory, gst::Rank)>) {
    if !processor {
        for (decoder, rank) in ranks.drain(..) {
            decoder.set_rank(rank);
        }
    } else if ranks.is_empty() {
        let decoders = gst::ElementFactory::factories_with_type(
            gst::ElementFactoryType::DECODER,
            gst::Rank::MARGINAL,
        );
        for decoder in decoders {
            let class = decoder.metadata(gst::ELEMENT_METADATA_KLASS);
            if class.is_some_and(|class| class.contains("Hardware")) {
                ranks.push((decoder.clone(), decoder.rank()));
                decoder.set_rank(gst::Rank::NONE);
            }
        }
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
    paint: Arc<Mutex<Paint>>,
    /// Lets fewer pictures through
    limit: gst::Element,
    /// A picture only moves while it fades.
    still: bool,
    failed: Arc<AtomicBool>,
    looping: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts it see-through, `fade` brings it in. `bell` rings if it breaks later on.
    pub fn start(
        wallpaper: &Wallpaper,
        graphics: &Graphics,
        from: gst::ClockTime,
        target: &Target,
        display: &GLDisplayWayland,
        bell: UnixStream,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::new();
        let (paint, limit, sink) = fill(&pipeline, wallpaper, graphics, target)?;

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
            paint,
            limit,
            still: !wallpaper.moving,
            failed,
            looping: None,
        };
        wait_for_picture(&player.pipeline, &bus)?;
        never_wait(&sink)?;
        player
            .go_to(from)
            .map_err(|_| anyhow!("It can't be played in a loop"))?;
        player.looping = Some(player.keep_going(bus, bell));
        player.pipeline.set_state(gst::State::Playing)?;
        Ok(player)
    }

    fn keep_going(&self, bus: gst::Bus, mut bell: UnixStream) -> JoinHandle<()> {
        let (pipeline, failed) = (self.pipeline.clone(), self.failed.clone());
        let paint = self.paint.clone();
        let repeat = move |flags| {
            let speed = paint.lock().unwrap().look.speed;
            seek(&pipeline, flags, gst::ClockTime::ZERO, speed)
        };
        std::thread::spawn(move || {
            for message in bus.iter_timed(gst::ClockTime::NONE) {
                let again = match message.view() {
                    gst::MessageView::SegmentDone(_) => repeat(gst::SeekFlags::empty()).is_ok(),
                    gst::MessageView::Eos(_) => repeat(gst::SeekFlags::FLUSH).is_ok(),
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
        let state = if on || self.still {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        let _ = self.pipeline.set_state(state);
    }

    /// 0 is see-through, 1 hides what is behind it
    pub fn fade(&self, visible: f32) {
        let mut paint = self.paint.lock().unwrap();
        paint.fade = visible;
        paint.set();
    }

    /// The fade is over.
    pub fn settle(&self) {
        self.fade(1.0);
        if self.still {
            self.pause(true);
            let _ = self.go_to(gst::ClockTime::ZERO);
        }
    }

    /// Changes what can change while it plays. For the rest, see [`Player::fits`].
    pub fn change(&self, look: &Look, graphics: &Graphics) {
        self.limit.set_property("max-rate", most(graphics));
        let mut paint = self.paint.lock().unwrap();
        let faster = paint.look.speed != look.speed;
        let other = paint.look != *look;
        paint.look = *look;
        paint.set();
        drop(paint);
        // One that stands still only draws again when it is sent somewhere.
        let stands = self.pipeline.current_state() != gst::State::Playing;
        if faster || (other && stands) {
            let _ = self.go_to(self.position());
        }
    }

    /// Whether [`Player::change`] is enough to go from one look to the other
    pub fn fits(old: (&Look, &Graphics), new: (&Look, &Graphics)) -> bool {
        (old.0.blur > 0.0) == (new.0.blur > 0.0)
            && old.1.resolution == new.1.resolution
            && old.1.processor == new.1.processor
    }

    pub fn position(&self) -> gst::ClockTime {
        self.pipeline.query_position().unwrap_or_default()
    }

    fn go_to(&self, position: gst::ClockTime) -> Result<(), gst::glib::BoolError> {
        let speed = self.paint.lock().unwrap().look.speed;
        seek(&self.pipeline, gst::SeekFlags::FLUSH, position, speed)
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

/// With SEGMENT, GStreamer says when the video is over instead of stopping, so it goes on without a gap.
fn seek(
    pipeline: &gst::Pipeline,
    flags: gst::SeekFlags,
    position: gst::ClockTime,
    speed: f32,
) -> Result<(), gst::glib::BoolError> {
    pipeline.seek(
        speed.into(),
        flags | gst::SeekFlags::SEGMENT,
        gst::SeekType::Set,
        position,
        gst::SeekType::None,
        gst::ClockTime::NONE,
    )
}

fn most(graphics: &Graphics) -> i32 {
    match graphics.fps {
        Graphics::MOST_FPS.. => i32::MAX,
        fps => fps as i32,
    }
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
    wallpaper: &Wallpaper,
    graphics: &Graphics,
    target: &Target,
) -> Result<(Arc<Mutex<Paint>>, gst::Element, gst::Element)> {
    let source = source(Path::new(&wallpaper.file))?;
    let make = |name: &str| gst::ElementFactory::make(name).build();
    let mut chain = Vec::new();
    if !wallpaper.moving {
        chain.push(make("imagefreeze")?);
        chain.push(only("video/x-raw(ANY), framerate=60/1")?);
    }
    let limit = make("videorate")?;
    limit.set_property("drop-only", true);
    limit.set_property("max-rate", most(graphics));
    let upload = make("glupload")?;
    chain.extend([limit.clone(), upload.clone(), make("glcolorconvert")?]);

    let draw = |code: &str, (width, height): (u32, u32)| -> Result<[gst::Element; 2]> {
        let shader = make("glshader")?;
        shader.set_property("fragment", format!("{HEAD}{code}"));
        let size = only(&format!(
            "video/x-raw(memory:GLMemory), format=RGBA, width={width}, height={height}, pixel-aspect-ratio=1/1"
        ))?;
        Ok([shader, size])
    };
    let (width, height) = target.size;
    let part = |pixels: u32| ((pixels as f32 * graphics.resolution) as u32).max(1);
    let size = (part(width), part(height));
    let smaller = |pixels: u32| (pixels / BLUR_SHRINKS).max(1);
    let small = (smaller(size.0), smaller(size.1));
    let mut blur = Vec::new();
    if wallpaper.look.blur > 0.0 {
        for code in [SHRINK, BLUR, BLUR] {
            let [shader, size] = draw(code, small)?;
            blur.push(shader.clone());
            chain.extend([shader, size]);
        }
    }
    let [shader, size] = draw(SHADER, size)?;
    chain.extend([shader.clone(), size]);
    let sink = make("glimagesinkelement")?;
    sink.set_property("ignore-alpha", false);
    sink.set_property("force-aspect-ratio", false); // the shader fits it already
    chain.push(sink.clone());
    pipeline.add(&source)?;
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    join(
        &source,
        chain[0].static_pad("sink").context("There is no way in")?,
    );

    // shortcut: a scaled screen gets as many pixels as its size in the units of the desktop, so 4K at 200 % looks like
    // 1080p. Draw with an own EGL surface instead of glimagesink's when people ask for more.
    let overlay = (sink.dynamic_cast_ref::<gst_video::VideoOverlay>())
        .context("glimagesink can't draw into the desktop")?;
    // SAFETY: the surface belongs to the connection that GStreamer gets, and `Screen` keeps it until the player is gone.
    unsafe { overlay.set_window_handle(target.surface.id().as_ptr() as usize) };
    overlay.set_render_rectangle(0, 0, width as i32, height as i32)?;

    let paint = Arc::new(Mutex::new(Paint {
        shader,
        blur,
        video: target.size,
        pixels: small,
        screen: target.size,
        look: wallpaper.look,
        fade: 0.0,
    }));
    paint.lock().unwrap().set();
    // The size of the video is only known once it runs.
    let known = paint.clone();
    let entry = upload.static_pad("sink").context("glupload has no sink")?;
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
        let mut paint = known.lock().unwrap();
        paint.video = ((f64::from(width) * stretch) as u32, height as u32);
        if paint.blur.is_empty() {
            paint.pixels = (width as u32, height as u32);
        }
        paint.set();
    });
    Ok((paint, limit, sink))
}

/// Lets only this kind of picture through, so the ones before it have to make it.
fn only(caps: &str) -> Result<gst::Element> {
    Ok(gst::ElementFactory::make("capsfilter")
        .property("caps", caps.parse::<gst::Caps>()?)
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_screen_or_shows_the_whole_picture() {
        let look = Look::default();
        let whole = Look {
            fit: Fit::Whole,
            ..look
        };
        let (screen, phone) = ((1920, 1080), (1080, 1920));
        assert_eq!(seen(screen, screen, &look), (1.0, 1.0));
        assert_eq!(seen(phone, screen, &look), (1.0, 0.31640625));
        assert_eq!(seen(phone, screen, &whole), (3.1604939, 1.0));
        assert_eq!(seen((4000, 1000), (2000, 1000), &look), (0.5, 1.0)); // too wide
        assert_eq!(seen((4000, 1000), (2000, 1000), &whole), (1.0, 2.0));
        let near = Look {
            fit: Fit::Stretch,
            zoom: 2.0,
            ..look
        };
        assert_eq!(seen(phone, screen, &near), (0.5, 0.5));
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
