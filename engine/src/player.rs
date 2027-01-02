// SPDX-License-Identifier: GPL-3.0-only

//! Plays one video on one screen, on the graphics card. Only between NVIDIA's decoder and OpenGL ES, which GStreamer
//! picks, the pictures go through the normal memory. Desktop OpenGL avoids that, but there a copy takes 8 ms: too slow for
//! 180 pictures a second, and where the video starts again it froze.

use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    fs::File,
    io::{BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::prelude::*;
use gst_gl::prelude::*;
use gst_gl_wayland::GLDisplayWayland;
use image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder};
use kosmicengine::{Fit, Graphics, Look, Wallpaper};
use sctk::reexports::protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_client::{Connection, Proxy};

use crate::{
    scene::{Scene, Wish, opening},
    screen::Target,
    smooth::Smooth,
};

/// The start of every shader. `scaled` makes a picture larger or smaller in one direction, from up to 31 of its pixels
/// (Lanczos), which keeps lines sharp and small patterns calm.
const HEAD: &str = "
#ifdef GL_ES
precision highp float;
#endif
varying vec2 v_texcoord;
uniform sampler2D tex;
float weight(float far) {
    float turn = 3.14159265 * far;
    return far < 0.001 ? 1.0 : 3.0 * sin(turn) * sin(turn / 3.0) / (turn * turn);
}
// `along` is the direction, `size` its pixels, and `shrink` how many of those become one.
vec3 scaled(vec2 place, vec2 along, float size, float shrink) {
    float middle = dot(place, along) * size - 0.5;
    if (shrink == 1.0 && abs(fract(middle + 0.5) - 0.5) < 0.01) return texture2D(tex, place).rgb;
    float wide = max(shrink, 1.0), reach = 3.0 * wide, stride = max(reach / 15.0, 1.0);
    float first = ceil(middle - reach), all = 0.0;
    vec2 across = place * (1.0 - along);
    vec3 sum = vec3(0.0);
    for (int i = 0; i < 31; i++) {
        float at = first + float(i) * stride;
        if (at > middle + reach) break;
        float part = weight(abs(at - middle) / wide);
        sum += texture2D(tex, across + along * (at + 0.5) / size).rgb * part;
        all += part;
    }
    vec3 color = sum / all;
    if (shrink < 1.0) {
        // Half as much of the halos next to hard lines
        vec3 one = texture2D(tex, across + along * (floor(middle) + 0.5) / size).rgb;
        vec3 two = texture2D(tex, across + along * (floor(middle) + 1.5) / size).rgb;
        color = mix(color, clamp(color, min(one, two), max(one, two)), 0.5);
    }
    return color;
}
";

/// Picks the seen part from left to right and makes it as wide as the screen. The height stays for `SHADER`.
const WIDTH: &str = "
uniform float seen_x, x, pixels_x, screen_x, mirror, pixelated;
void main() {
    float place = v_texcoord.x * seen_x + x * (1.0 - seen_x);
    float shrink = seen_x * pixels_x / screen_x;
    if (mirror > 0.5) place = 1.0 - place;
    if (pixelated > 0.5) {
        place = (floor(place * pixels_x) + 0.5) / pixels_x;
        shrink = 1.0;
    }
    gl_FragColor = vec4(scaled(vec2(place, v_texcoord.y), vec2(1.0, 0.0), pixels_x, shrink), 1.0);
}";

/// Does the same from top to bottom, changes the colors and makes it as see-through as asked. `glshader` sets `time`
/// itself, and would also set `width` and `height`.
const SHADER: &str = "
uniform float fade, time;
uniform float seen_x, seen_y, x, y, pixels_x, pixels_y, screen_x, screen_y;
uniform float pixelated;
uniform float brightness, contrast, gamma, saturation, hue, warmth;
uniform float sharpness, vignette, grain;
vec3 at(vec2 place) { return texture2D(tex, place).rgb; }
void main() {
    vec2 seen = vec2(seen_x, seen_y);
    vec2 real = v_texcoord * seen + vec2(x, y) * (1.0 - seen);
    bool outside = any(lessThan(real, vec2(0.0))) || any(greaterThan(real, vec2(1.0)));
    vec2 place = vec2(v_texcoord.x, real.y);
    float shrink = seen_y * pixels_y / screen_y;
    if (pixelated > 0.5) {
        place.y = (floor(place.y * pixels_y) + 0.5) / pixels_y;
        shrink = 1.0;
    }
    vec3 color = scaled(place, vec2(0.0, 1.0), pixels_y, shrink);
    if (sharpness > 0.0) {
        // One pixel of the screen or of the video, whichever is larger
        vec2 right = vec2(max(1.0 / screen_x, 1.0 / (seen_x * pixels_x)), 0.0);
        vec2 down = vec2(0.0, max(seen_y / screen_y, 1.0 / pixels_y));
        vec3 around = at(place + right) + at(place - right) + at(place + down) + at(place - down);
        color += (at(place) * 4.0 - around) * sharpness;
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
    vec3 noise = fract((gl_FragCoord.xyx + fract(time) * 61.0) * 0.1031);
    noise += dot(noise, noise.yzx + 33.33);
    // Without grain it is less than one step of a color. That changes no exact color, and hides stripes in soft ones.
    color += (fract((noise.x + noise.y) * noise.z) - 0.5) * (0.3 * grain + 0.0035);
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

/// Blurs in one direction. `wide` is one standard deviation, in steps. A step is a whole pixel for as long as possible,
/// because everything between two pixels is blurred already.
const BLUR: &str = "
uniform float step_x, step_y, wide;
void main() {
    vec3 sum = vec3(0.0);
    float all = 0.0;
    for (int i = -12; i <= 12; i++) {
        float far = float(i) / wide;
        float weight = exp(-0.5 * far * far);
        sum += texture2D(tex, v_texcoord + float(i) * vec2(step_x, step_y)).rgb * weight;
        all += weight;
    }
    gl_FragColor = vec4(sum / all, 1.0);
}";
/// How far the strongest blur reaches, as a part of the picture's height
const BLUR_REACH: f32 = 0.06;
/// So many pixels of its picture are one standard deviation of a blur, up to twice as many. With fewer, making that
/// picture smaller would blur more than the blur itself.
const BLUR_PIXELS: f32 = 4.0;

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

/// Where on the picture the mouse is, if it is at this `place` of the screen. All from 0 to 1. Next to it there is none.
pub fn on_picture(
    place: (f32, f32),
    picture: (u32, u32),
    screen: (u32, u32),
    look: &Look,
) -> Option<(f32, f32)> {
    let seen = seen(picture, screen, look);
    let x = place.0 * seen.0 + look.x * (1.0 - seen.0);
    let y = place.1 * seen.1 + look.y * (1.0 - seen.1);
    let there = [x, y].iter().all(|at| (0.0..=1.0).contains(at));
    there.then_some((if look.mirror { 1.0 - x } else { x }, y))
}

/// The size of the picture that gets blurred: all the pixels that can be seen for a gentle blur, a quarter of them in
/// each direction for a strong one.
fn blurred(video: (u32, u32), screen: (u32, u32), look: &Look) -> (u32, u32) {
    let seen = seen(video, screen, look);
    let whole = (screen.0 as f32 / seen.0, screen.1 as f32 / seen.1);
    let shrink = match look.blur * BLUR_REACH / 3.0 * whole.1 / BLUR_PIXELS {
        ..1.0 => 1.0,
        ..2.0 => 2.0,
        _ => 4.0,
    };
    let size = |whole: f32, video: u32| ((whole / shrink).round() as u32).clamp(1, video.max(1));
    (size(whole.0, video.0), size(whole.1, video.1))
}

/// What the shaders of one screen need to know.
struct Paint {
    /// Make it as wide and as high as the screen
    shaders: [gst::Element; 2],
    /// Shrinks it, and blurs it to the side and downwards. Empty without a blur.
    blur: Vec<gst::Element>,
    /// Say how large the pictures of `blur` and of the first of `shaders` are
    sizes: Vec<gst::Element>,
    /// With square pixels
    video: (u32, u32),
    /// As it is in the file
    real: (u32, u32),
    /// The pixels that `shaders` get
    pixels: (u32, u32),
    /// And those they make of it
    screen: (u32, u32),
    look: Look,
    fade: f32,
    /// How much of it is there where the video starts again, see [`Player`]
    part: f32,
}

impl Paint {
    fn set(&mut self) {
        let look = &self.look;
        let pixels = match self.blur.as_slice() {
            [] => self.real,
            _ => blurred(self.video, self.screen, look),
        };
        if self.pixels != pixels {
            self.pixels = pixels;
            let (wide, blur) = self.sizes.split_last().expect("fill makes them");
            blur.iter().for_each(|only| resize(only, pixels));
            // Left to itself, GStreamer would already make it as high as the screen here, and badly.
            resize(wide, (self.screen.0, pixels.1));
        }
        let (seen_x, seen_y) = seen(self.video, self.screen, look);
        let on = |on: bool| if on { 1.0_f32 } else { 0.0 };
        let uniforms = gst::Structure::builder("uniforms")
            .field("fade", self.fade * self.part)
            .field("seen_x", seen_x)
            .field("seen_y", seen_y)
            .field("x", look.x)
            .field("y", look.y)
            .field("pixels_x", self.pixels.0 as f32)
            .field("pixels_y", self.pixels.1 as f32)
            .field("screen_x", self.screen.0 as f32)
            .field("screen_y", self.screen.1 as f32)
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
        for shader in &self.shaders {
            shader.set_property("uniforms", &uniforms);
        }

        // A quarter of a pixel in the smaller picture, and nothing if it is not smaller
        let shrink = |pixels: u32, video: u32| {
            let same = pixels as f32 / video.max(1) as f32;
            0.25 / pixels as f32 * (1.0 - same * same).max(0.0).sqrt()
        };
        // How far a step goes, and how many of them are one standard deviation
        let blur = |pixels: u32, video: u32| {
            let wide = look.blur * BLUR_REACH / 3.0 * self.video.1 as f32 / video.max(1) as f32;
            let wide = (wide * pixels as f32).max(0.01);
            let step = (wide / 4.0).max(1.0);
            (step / pixels as f32, wide / step)
        };
        let (width, height) = pixels;
        let (side, side_wide) = blur(width, self.video.0);
        let (down, down_wide) = blur(height, self.video.1);
        let shrink = (shrink(width, self.video.0), shrink(height, self.video.1));
        let steps = [
            (shrink.0, shrink.1, 1.0),
            (side, 0.0, side_wide),
            (0.0, down, down_wide),
        ];
        for (shader, (step_x, step_y, wide)) in self.blur.iter().zip(steps) {
            let uniforms = gst::Structure::builder("uniforms")
                .field("step_x", step_x)
                .field("step_y", step_y)
                .field("wide", wide)
                .build();
            shader.set_property("uniforms", uniforms);
        }
    }
}

fn hardware_decoders() -> impl Iterator<Item = gst::ElementFactory> {
    let kind = gst::ElementFactoryType::DECODER;
    let decoders = gst::ElementFactory::factories_with_type(kind, gst::Rank::MARGINAL);
    decoders.into_iter().filter(|decoder| {
        let class = decoder.metadata(gst::ELEMENT_METADATA_KLASS);
        class.is_some_and(|class| class.contains("Hardware"))
    })
}

/// Asks the graphics card what it can decode. That takes NVIDIA's half a second, so it is done while COSMIC still starts.
pub fn load_decoders() {
    for decoder in hardware_decoders() {
        let _ = decoder.load(); // if that fails, the first video says why
    }
}

/// Whether the graphics card's decoders may be used. GStreamer takes the one with the highest rank.
pub fn decode_with(processor: bool, ranks: &mut Vec<(gst::ElementFactory, gst::Rank)>) {
    if !processor {
        for (decoder, rank) in ranks.drain(..) {
            decoder.set_rank(rank);
        }
    } else if ranks.is_empty() {
        for decoder in hardware_decoders() {
            ranks.push((decoder.clone(), decoder.rank()));
            decoder.set_rank(gst::Rank::NONE);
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

/// NVIDIA's driver waits for the graphics card by asking it again and again, which took more of the processor than
/// everything else together. This lets it sleep instead. Without NVIDIA there is no such context, and nothing to do.
fn let_it_sleep(pipeline: &gst::Pipeline) {
    unsafe extern "C" {
        fn dlopen(name: *const c_char, how: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const NOW: c_int = 2; // RTLD_NOW
    const BLOCKING_SYNC: c_uint = 4; // CU_CTX_SCHED_BLOCKING_SYNC
    let context = pipeline.context("gst.cuda.context");
    let Some(context) = context.and_then(|context| {
        let context = context
            .structure()
            .get::<gst::glib::Object>("gst.cuda.context");
        context.ok()
    }) else {
        return;
    };
    // SAFETY: both libraries are there already, because the context comes from them, and these are their functions.
    unsafe {
        let gst = dlopen(c"libgstcuda-1.0.so.0".as_ptr(), NOW);
        let cuda = dlopen(c"libcuda.so.1".as_ptr(), NOW);
        if gst.is_null() || cuda.is_null() {
            return;
        }
        let push = dlsym(gst, c"gst_cuda_context_push".as_ptr());
        let pop = dlsym(gst, c"gst_cuda_context_pop".as_ptr());
        let set = dlsym(cuda, c"cuCtxSetFlags".as_ptr()); // since CUDA 12.1
        if push.is_null() || pop.is_null() || set.is_null() {
            return;
        }
        let push: extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(push);
        let pop: extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(pop);
        let set: extern "C" fn(c_uint) -> c_int = std::mem::transmute(set);
        if push(context.as_ptr().cast()) != 0 {
            set(BLOCKING_SYNC); // if that fails, it is as before
            pop(std::ptr::null_mut());
        }
    }
}

/// Who made the driver that draws
fn who_draws(display: &GLDisplayWayland) -> Option<String> {
    const GL_VENDOR: c_uint = 0x1F00;
    let context = gst_gl::GLContext::new(display);
    context.create(gst_gl::GLContext::NONE).ok()?;
    let (send, who) = mpsc::channel();
    context.thread_add(move |context| {
        let ask = context.proc_address("glGetString");
        // SAFETY: that is how OpenGL defines it, and this is the thread that draws.
        let name = (ask != 0).then(|| unsafe {
            let ask: extern "C" fn(c_uint) -> *const c_char = std::mem::transmute(ask);
            ask(GL_VENDOR)
        });
        let name = name.filter(|name| !name.is_null());
        // SAFETY: the driver keeps it for as long as it runs.
        let name = name.map(|name| {
            unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned()
        });
        let _ = send.send(name);
    });
    who.recv().ok()?
}

/// Don't wait until the screen wants the next picture. One that sleeps or is gone never does, and stopping the player
/// would wait for it forever. The pictures come at the pace of the video anyway.
fn never_wait(context: &gst_gl::GLContext) -> Result<()> {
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

/// GStreamer sets a fence after every step, ten for each picture, and NVIDIA's driver never gives back the last 16 bytes of
/// one. That was over 30 MB an hour. They are for drawing with several contexts, and a film has only one. GStreamer does
/// without them where the driver has none, so this takes them out of its table of the driver's functions.
fn no_fences(context: &gst_gl::GLContext) {
    /// The size of the table in GStreamer 1.24. It only gets longer.
    const FUNCTIONS: usize = 371;
    context.thread_add(|context| {
        let fence = context.proc_address("glFenceSync");
        // SAFETY: the table has nothing but functions, and this is the thread that uses it.
        unsafe {
            let table = (*context.as_ptr()).gl_vtable.cast::<usize>();
            let place = (0..FUNCTIONS).find(|i| fence != 0 && *table.add(*i) == fence);
            if let Some(place) = place {
                *table.add(place) = 0;
            }
        }
    });
}

/// The `wl_surface` that GStreamer draws into. It only tells the window around it.
fn surface(context: &gst_gl::GLContext) -> Option<*mut c_void> {
    /// `struct wl_egl_window`, which every driver for Wayland reads as well
    #[repr(C)]
    struct Window {
        version: isize,
        sizes: [i32; 6],
        driver: [*mut c_void; 3],
        surface: *mut c_void,
    }
    let window = context.window()?;
    // SAFETY: on Wayland it is one of these, and it stays as long as the pipeline.
    unsafe {
        let window = gst_gl::ffi::gst_gl_window_get_window_handle(window.as_ptr()) as *const Window;
        let window = window.as_ref()?;
        (window.version >= 3).then_some(window.surface)
    }
}

/// The shortest video that fades into itself. A shorter one would not be ready again in time.
pub const SHORTEST: f32 = 1.0;
/// The next turn starts this many seconds before it is needed.
const SPARE: f32 = 0.05;

/// How many seconds of the video the end fades into the start
fn loop_fade(look: &Look, length: f32) -> f32 {
    (look.loop_fade * look.speed).min(length / 4.0)
}

/// How much of the upper film is there. The lower one always is, so together there is never a gap.
fn part(place: f32, length: f32, fade: f32) -> f32 {
    (place.min(length - place) / fade.max(0.001)).clamp(0.0, 1.0)
}

/// Where a video starts
pub enum Begin<'a> {
    Start,
    /// Where its picture is, so that it is the picture that starts to move
    Picture,
    /// Where this one is, which shows the same video
    Old(&'a Player),
}

/// So many seconds a copy gets ready while the video still plays, so that it goes on with the very next picture.
const READY: f32 = 0.4;

/// `place` in a video that goes around in `turn`. A picture has no time.
fn around(place: gst::ClockTime, turn: gst::ClockTime) -> gst::ClockTime {
    let turns = place.nseconds().checked_rem(turn.nseconds());
    turns.map_or(place, gst::ClockTime::from_nseconds)
}

/// Which films of a player run
struct Turns {
    paused: bool,
    films: Vec<(gst::Pipeline, bool)>,
}

impl Turns {
    fn pause(&mut self, on: bool) {
        self.paused = on;
        for (pipeline, runs) in &self.films {
            let _ = pipeline.set_state(self.state(*runs));
        }
    }

    fn run(&mut self, which: usize, on: bool) {
        let state = self.state(on);
        if let Some((pipeline, runs)) = self.films.get_mut(which)
            && *runs != on
        {
            *runs = on;
            let _ = pipeline.set_state(state);
        }
    }

    fn state(&self, runs: bool) -> gst::State {
        if runs && !self.paused {
            gst::State::Playing
        } else {
            gst::State::Paused
        }
    }
}

/// The way of a video from its file to the screen
struct Film {
    pipeline: gst::Pipeline,
    paint: Arc<Mutex<Paint>>,
    /// Lets fewer pictures through, and makes more of them for a slow video. A scene comes at the right pace.
    pace: Option<(gst::Element, Smooth)>,
    /// Where the pictures come to the graphics card
    entry: gst::Pad,
    /// Draws them on the screen
    sink: gst::Element,
    /// Seconds of a video that fades into itself. The others go on by themselves.
    length: Option<f32>,
    looping: Option<JoinHandle<()>>,
    /// Makes it as large as the screen
    viewport: Option<WpViewport>,
}

impl Film {
    /// Waits at its first picture, see-through. `other` is a film of the same player.
    fn open(
        other: Option<&Self>,
        wallpaper: &Wallpaper,
        graphics: &Graphics,
        target: &Target,
        display: &GLDisplayWayland,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::new();
        // Left alone, every film opens NVIDIA's decoder anew, which takes 170 MiB of the graphics card each time.
        if let Some(cuda) = other.and_then(|film| film.pipeline.context("gst.cuda.context")) {
            pipeline.set_context(&cuda);
        }
        let mut film = fill(pipeline, None, wallpaper, graphics, target, display)?;
        wait_for_picture(&film.pipeline, &film.bus()?)?;
        let_it_sleep(&film.pipeline);
        film.appear(target)?;
        Ok(film)
    }

    /// The same for a scene. Its first picture takes seconds, [`Player::ready`] waits for it.
    fn begin(
        scene: &Scene,
        wallpaper: &Wallpaper,
        graphics: &Graphics,
        target: &Target,
        display: &GLDisplayWayland,
    ) -> Result<Self> {
        let pipeline = gst::Pipeline::new();
        let film = fill(pipeline, Some(scene), wallpaper, graphics, target, display)?;
        // If one of these fails, the reason comes over the bus.
        let _ = film.pipeline.set_state(gst::State::Ready);
        scene.begin();
        let _ = film.pipeline.set_state(gst::State::Paused);
        Ok(film)
    }

    fn bus(&self) -> Result<gst::Bus> {
        self.pipeline.bus().context("The pipeline has no bus")
    }

    /// Its first picture is there, still see-through.
    fn appear(&mut self, target: &Target) -> Result<()> {
        let context = (self.sink).property::<Option<gst_gl::GLContext>>("context");
        let context = context.context("The video is not drawn with OpenGL")?;
        never_wait(&context)?;
        no_fences(&context);
        let surface = surface(&context).context("GStreamer draws into something unknown")?;
        // SAFETY: GStreamer got its connection from `display`.
        self.viewport = Some(unsafe { target.fit(surface) }?);
        Ok(())
    }

    /// Starts the other film shortly before this one ends. `which` is 0 for the lower one and 1 for the upper one, which
    /// fades in and out.
    fn take_turns(&self, which: usize, turns: Arc<Mutex<Turns>>) {
        let Some(length) = self.length else { return };
        let paint = self.paint.clone();
        self.entry
            .add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                let place = info.buffer().and_then(|buffer| {
                    let segment = pad.sticky_event::<gst::event::Segment>(0)?;
                    let segment = segment.segment().downcast_ref::<gst::ClockTime>()?;
                    segment.to_stream_time(buffer.pts()?)
                });
                let Some(place) = place.map(gst::ClockTime::seconds_f32) else {
                    return gst::PadProbeReturn::Ok;
                };
                let mut paint = paint.lock().unwrap();
                let fade = loop_fade(&paint.look, length);
                let part = part(place, length, fade);
                if which == 1 && paint.part != part {
                    paint.part = part;
                    paint.set();
                }
                drop(paint);
                if place + fade + SPARE >= length {
                    turns.lock().unwrap().run(1 - which, true);
                }
                gst::PadProbeReturn::Ok
            });
    }

    /// `bell` rings if it breaks.
    fn keep_going(
        &mut self,
        which: usize,
        turns: Arc<Mutex<Turns>>,
        failed: Arc<AtomicBool>,
        mut bell: UnixStream,
    ) -> Result<()> {
        let bus = self.bus()?;
        let pipeline = self.pipeline.clone();
        let paint = self.paint.clone();
        let takes_turns = self.length.is_some();
        let repeat = move |flags| {
            let speed = paint.lock().unwrap().look.speed;
            seek(&pipeline, flags, gst::ClockTime::ZERO, speed).is_ok()
        };
        self.looping = Some(std::thread::spawn(move || {
            for message in bus.iter_timed(gst::ClockTime::NONE) {
                let again = match message.view() {
                    gst::MessageView::SegmentDone(_) => repeat(gst::SeekFlags::SEGMENT),
                    gst::MessageView::Eos(_) if takes_turns => {
                        let mut turns = turns.lock().unwrap();
                        turns.run(1 - which, true); // if the file is shorter than it says
                        turns.run(which, false);
                        drop(turns);
                        repeat(gst::SeekFlags::FLUSH)
                    }
                    gst::MessageView::Eos(_) => {
                        repeat(gst::SeekFlags::FLUSH | gst::SeekFlags::SEGMENT)
                    }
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
        }));
        Ok(())
    }

    fn position(&self) -> gst::ClockTime {
        self.pipeline.query_position().unwrap_or_default()
    }

    /// With SEGMENT, GStreamer says when the video is over instead of stopping, so it goes on without a gap.
    fn go_to(
        &self,
        how: gst::SeekFlags,
        position: gst::ClockTime,
    ) -> Result<(), gst::glib::BoolError> {
        let speed = self.paint.lock().unwrap().look.speed;
        let mut flags = gst::SeekFlags::FLUSH | how;
        flags.set(gst::SeekFlags::SEGMENT, self.length.is_none());
        seek(&self.pipeline, flags, position, speed)
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        if let Some(looping) = self.looping.take() {
            let quit = gst::message::Application::new(gst::Structure::new_empty("quit"));
            if self.pipeline.post_message(quit).is_ok() {
                let _ = looping.join();
            }
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
    }
}

/// Every screen has one of its own. A screen that is switched off holds up its player, and must not stop the others.
/// Sharing one decoder with a `tee` takes twice as much of the processor anyway.
pub struct Player {
    /// Two of them play a video that fades into itself. They take turns, the second one is above the first.
    films: Vec<Film>,
    /// Where in the video its file starts, see [`Player::start`], and how long that file is
    first: gst::ClockTime,
    length: gst::ClockTime,
    turns: Arc<Mutex<Turns>>,
    /// A picture only moves while it fades.
    still: bool,
    failed: Arc<AtomicBool>,
    /// Only for a scene. It ends after the films.
    live: Option<Live>,
}

/// What a scene has that a video doesn't
struct Live {
    scene: Arc<Scene>,
    target: Target,
    /// Until it can be seen
    coming: Option<Coming>,
}

struct Coming {
    since: Instant,
    /// How long it opens
    intro: Duration,
    bell: UnixStream,
}

/// So long a scene may take for its first picture. The slowest one of 16 took 2.4 seconds.
const PATIENCE: Duration = Duration::from_secs(30);
/// How often to look whether it is there
const LOOK_AGAIN: Duration = Duration::from_millis(50);

impl Player {
    /// Starts it see-through, `fade` brings it in. `bell` rings if it breaks later on.
    /// `copy` has the loop fade in it already and starts at this place of the video. All other places are in the video itself.
    pub fn start(
        wallpaper: &Wallpaper,
        copy: Option<&(PathBuf, gst::ClockTime)>,
        graphics: &Graphics,
        from: Begin,
        target: &Target,
        display: &GLDisplayWayland,
        bell: UnixStream,
    ) -> Result<Self> {
        if wallpaper.is_scene() {
            return Self::scene(wallpaper, graphics, from, target, display, bell);
        }
        let mut wallpaper = wallpaper.clone();
        if let Some((file, _)) = copy {
            wallpaper.file = file.to_string_lossy().into();
            wallpaper.look.loop_fade = 0.0;
        }
        let open = |other| Film::open(other, &wallpaper, graphics, target, display);
        let mut films = vec![open(None)?];
        let length = films[0].pipeline.query_duration::<gst::ClockTime>();
        let whole = length.unwrap_or_default();
        let length = whole.seconds_f32();
        if wallpaper.moving && wallpaper.look.loop_fade > 0.0 && length >= SHORTEST {
            match open(films.first()) {
                Ok(film) => films.push(film),
                Err(err) => eprintln!("{} can't fade into itself: {err:#}", wallpaper.name),
            }
        }
        let turns = Turns {
            paused: false,
            films: (films.iter().enumerate())
                .map(|(which, film)| (film.pipeline.clone(), which == 0))
                .collect(),
        };
        let pair = films.len() == 2;
        let mut turn = whole;
        if pair {
            turn -= gst::ClockTime::from_seconds_f32(loop_fade(&wallpaper.look, length));
        }
        let first = copy.map_or(gst::ClockTime::ZERO, |copy| copy.1);
        // Only a copy comes by itself. For everything else someone waits.
        let ready = match (&from, copy) {
            (Begin::Old(_), Some(_)) => {
                gst::ClockTime::from_seconds_f32(READY * wallpaper.look.speed)
            }
            _ => gst::ClockTime::ZERO,
        };
        let place = match &from {
            Begin::Old(old) => around(old.position() + ready, turn),
            _ => gst::ClockTime::ZERO,
        };
        let start = match from {
            Begin::Picture if copy.is_some() => START, // there its picture is
            Begin::Picture => its_picture(Path::new(&wallpaper.file), whole),
            _ => {
                let place = place + turn - around(first, turn);
                (gst::SeekFlags::empty(), around(place, turn))
            }
        };
        let mut player = Self {
            films,
            first,
            length: whole,
            turns: Arc::new(Mutex::new(turns)),
            still: !wallpaper.moving,
            failed: Arc::new(AtomicBool::new(false)),
            live: None,
        };
        for (which, film) in player.films.iter_mut().enumerate() {
            film.length = pair.then_some(length);
            film.take_turns(which, player.turns.clone());
            let (how, place) = if which == 0 { start } else { START };
            film.go_to(how, place)
                .map_err(|_| anyhow!("It can't be played in a loop"))?;
            let bell = bell.try_clone()?;
            film.keep_going(which, player.turns.clone(), player.failed.clone(), bell)?;
        }
        if let Begin::Old(old) = from
            && !ready.is_zero()
        {
            let _ = player.films[0].pipeline.state(gst::ClockTime::SECOND); // until it has the picture
            let left = around(place + turn - around(old.position(), turn), turn);
            if left <= ready {
                std::thread::sleep(Duration::from(left).div_f32(wallpaper.look.speed));
            }
        }
        player.pause(false);
        Ok(player)
    }

    /// The scene of an old player goes on, so only the film is new.
    fn scene(
        wallpaper: &Wallpaper,
        graphics: &Graphics,
        from: Begin,
        target: &Target,
        display: &GLDisplayWayland,
        bell: UnixStream,
    ) -> Result<Self> {
        let wish = wish(wallpaper, graphics, target);
        let scene = match from {
            Begin::Old(Self {
                live: Some(live), ..
            }) => {
                live.scene.change(wish);
                live.scene.clone()
            }
            _ => Arc::new(Scene::new(Path::new(&wallpaper.file), wish)?),
        };
        let film = Film::begin(&scene, wallpaper, graphics, target, display)?;
        // It doesn't take turns, and when the scene rests its film goes on, so a new look can be seen.
        let turns = Turns {
            paused: false,
            films: Vec::new(),
        };
        let coming = Coming {
            since: Instant::now(),
            intro: Duration::from_secs_f32(wallpaper.intro / wallpaper.look.speed),
            bell,
        };
        Ok(Self {
            films: vec![film],
            first: gst::ClockTime::ZERO,
            length: gst::ClockTime::ZERO,
            turns: Arc::new(Mutex::new(turns)),
            still: false,
            failed: Arc::new(AtomicBool::new(false)),
            live: Some(Live {
                scene,
                target: target.clone(),
                coming: Some(coming),
            }),
        })
    }

    /// Whether it can be seen now. If not, this tells when to ask again. Only scenes need that.
    pub fn ready(&mut self) -> Result<Option<Duration>> {
        let Some(live) = &mut self.live else {
            return Ok(None);
        };
        let Some(coming) = &live.coming else {
            return Ok(None);
        };
        let film = &mut self.films[0];
        if film.looping.is_none() {
            if !has_picture(film.bus()?.pop_filtered(&FIRST))? {
                ensure!(coming.since.elapsed() < PATIENCE, "It does not start");
                return Ok(Some(LOOK_AGAIN));
            }
            film.appear(&live.target)?;
            let bell = coming.bell.try_clone()?;
            film.keep_going(0, self.turns.clone(), self.failed.clone(), bell)?;
            film.pipeline.set_state(gst::State::Playing)?;
        }
        let ended = live.scene.ended() || self.failed.load(Ordering::Relaxed);
        ensure!(!ended, "It ended again at once");
        let running = live.scene.running().unwrap_or_default();
        let left = coming.intro.saturating_sub(running);
        if left.is_zero() {
            live.coming = None;
        }
        Ok(live.coming.is_some().then_some(left))
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn pause(&self, on: bool) {
        if let Some(live) = &self.live {
            live.scene.pause(on);
        }
        self.turns.lock().unwrap().pause(on);
    }

    /// 0 is see-through, 1 hides what is behind it
    pub fn fade(&self, visible: f32) {
        for film in &self.films {
            let mut paint = film.paint.lock().unwrap();
            paint.fade = visible;
            paint.set();
        }
        if let Some(live) = &self.live {
            live.scene.again();
        }
    }

    /// The fade is over.
    pub fn settle(&self) {
        self.fade(1.0);
        if self.still {
            self.pause(true);
            let _ = self.films[0].go_to(START.0, START.1);
        }
    }

    /// Changes what can change while it plays. For the rest, see [`Player::fits`].
    pub fn change(&self, wallpaper: &Wallpaper, graphics: &Graphics) {
        let look = &wallpaper.look;
        let runs = self.running();
        for (which, film) in self.films.iter().enumerate() {
            if let Some((limit, smooth)) = &film.pace {
                limit.set_property("max-rate", in_video(most(graphics), look.speed));
                smooth.limit(most(graphics));
            }
            let mut paint = film.paint.lock().unwrap();
            let faster = paint.look.speed != look.speed;
            let other = paint.look != *look;
            paint.look = *look;
            paint.set();
            drop(paint);
            // One that stands still only draws again when it is sent somewhere. One that waits for its turn can't be seen.
            let stands = || film.pipeline.current_state() != gst::State::Playing;
            if self.live.is_none() && (faster || (other && runs[which] && stands())) {
                let _ = film.go_to(gst::SeekFlags::empty(), film.position());
            }
        }
        if let Some(live) = &self.live {
            (live.scene).change(wish(wallpaper, graphics, &live.target));
        }
    }

    /// Whether [`Player::change`] is enough to go from one look to the other
    pub fn fits(old: (&Look, &Graphics), new: (&Look, &Graphics)) -> bool {
        (old.0.blur > 0.0) == (new.0.blur > 0.0)
            && (old.0.loop_fade > 0.0) == (new.0.loop_fade > 0.0)
            && old.1.resolution == new.1.resolution
            && old.1.processor == new.1.processor
    }

    /// Of the newer turn, while there are two
    pub fn position(&self) -> gst::ClockTime {
        let films = self.films.iter().zip(self.running());
        let running = films.filter(|(_, runs)| *runs);
        let positions = running.map(|(film, _)| film.position());
        around(
            positions.min().unwrap_or_default() + self.first,
            self.length,
        )
    }

    fn running(&self) -> Vec<bool> {
        let turns = self.turns.lock().unwrap();
        turns.films.iter().map(|(_, runs)| *runs).collect()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // They know each other, and would keep each other forever.
        let films = std::mem::take(&mut self.turns.lock().unwrap().films);
        drop(films);
    }
}

const START: (gst::SeekFlags, gst::ClockTime) = (gst::SeekFlags::empty(), gst::ClockTime::ZERO);

/// Where in a video the picture is that COSMIC shows. The first ones are often black. A copy that goes around starts there.
pub fn its_picture(file: &Path, length: gst::ClockTime) -> (gst::SeekFlags, gst::ClockTime) {
    if kosmicengine::is_around(file) {
        START
    } else {
        (gst::SeekFlags::KEY_UNIT, length / 4)
    }
}

fn seek(
    pipeline: &gst::Pipeline,
    flags: gst::SeekFlags,
    position: gst::ClockTime,
    speed: f32,
) -> Result<(), gst::glib::BoolError> {
    pipeline.seek(
        speed.into(),
        flags,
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

/// How a scene has to be drawn for this screen
fn wish(wallpaper: &Wallpaper, graphics: &Graphics, target: &Target) -> Wish {
    Wish {
        size: pixels(target.size, graphics),
        rate: rate(target.rate, graphics),
        look: wallpaper.look,
        screen: Some(target.name.clone()),
        options: wallpaper.options.clone(),
    }
}

/// More pictures than the screen shows would be for nothing.
fn rate(screen: f32, graphics: &Graphics) -> u32 {
    (screen.round() as u32).min(most(graphics) as u32)
}

/// How many of them someone wants to have drawn
fn pixels((width, height): (u32, u32), graphics: &Graphics) -> (u32, u32) {
    let part = |pixels: u32| ((pixels as f32 * graphics.resolution) as u32).max(1);
    (part(width), part(height))
}

/// The same limit for a second of the video, which takes longer or shorter than a real one
fn in_video(most: i32, speed: f32) -> i32 {
    (most as f32 / speed).round() as i32
}

/// Saves one picture of a wallpaper, from a quarter into it if it is a video. Tells whether it moves.
pub fn picture(file: &Path, to: &Path) -> Result<bool> {
    gst::init()?;
    take(file, &[make("videoconvert")?], to)
}

/// The same picture the way the wallpaper looks on a screen of this size. The video starts there too, so after logging in
/// it only begins to move.
pub fn still(wallpaper: &Wallpaper, screen: (u32, u32), to: &Path) -> Result<()> {
    if wallpaper.is_scene() {
        // From its photo, or from a new one if it has other options
        let file = Path::new(&wallpaper.file);
        let new = to.with_extension("photo");
        let other = !wallpaper.options.is_empty();
        if other {
            photo(file, &wallpaper.options, &new)?;
        }
        let photo = if other {
            &new
        } else {
            &file.with_file_name("picture.jpg")
        };
        let picture = Wallpaper {
            file: photo.to_string_lossy().into(),
            moving: false,
            ..wallpaper.clone()
        };
        let made = still(&picture, screen, to);
        let _ = std::fs::remove_file(new);
        return made;
    }
    gst::init()?;
    let Drawing {
        mut chain, paint, ..
    } = drawing(wallpaper, &Graphics::default(), screen)?;
    let mut paint = paint.lock().unwrap();
    paint.fade = 1.0;
    paint.set();
    drop(paint);
    chain.extend([make("gldownload")?, make("videoconvert")?]);
    take(Path::new(&wallpaper.file), &chain, to)?;
    Ok(())
}

fn take(file: &Path, chain: &[gst::Element], to: &Path) -> Result<bool> {
    let source = source(file)?;
    let sink = make("fakesink")?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&source, &sink])?;
    pipeline.add_many(chain)?;
    gst::Element::link_many(chain)?;
    let (first, last) = (&chain[0], &chain[chain.len() - 1]);
    // From the normal memory, not from the graphics card's
    last.link_filtered(&sink, &"video/x-raw".parse()?)?;
    join(
        &source,
        first.static_pad("sink").context("There is no way in")?,
    );
    let bus = pipeline.bus().context("The pipeline has no bus")?;
    let taken = (|| {
        wait_for_picture(&pipeline, &bus)?;
        // A picture has no length, and a gif with a single picture becomes a video of 100 ms.
        let length = (pipeline.query_duration::<gst::ClockTime>())
            .filter(|length| *length > gst::ClockTime::from_mseconds(100));
        if let Some(length) = length {
            let (how, at) = its_picture(file, length);
            if pipeline
                .seek_simple(gst::SeekFlags::FLUSH | how, at)
                .is_ok()
            {
                wait_for_picture(&pipeline, &bus)?;
            }
        }
        let sample = (sink.property::<Option<gst::Sample>>("last-sample"))
            .context("There is no picture in it")?;
        save(&sample, to)?;
        Ok(length.is_some())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    taken
}

fn save(sample: &gst::Sample, to: &Path) -> Result<()> {
    let mut picture = sample.clone();
    // From 0 to 255, like everyone reads a JPEG. GStreamer would save the 16 to 235 of a video as they are, unless they
    // become red, green and blue first.
    for next in [
        "video/x-raw, format=ARGB64",
        "video/x-raw, format=Y444, colorimetry=1:4:7:1",
        "image/jpeg",
    ] {
        let time = gst::ClockTime::from_seconds(10);
        picture = gst_video::convert_sample(&picture, &next.parse()?, Some(time))?;
    }
    let jpeg = picture.buffer().context("There is no picture in it")?;
    std::fs::write(to, &jpeg.map_readable()?)?;
    Ok(())
}

/// Changes nothing.
const SAME: &str = "
void main() {
    gl_FragColor = vec4(texture2D(tex, v_texcoord).rgb, 1.0);
}";

/// A photo of a scene is so large, or larger to one side.
const PHOTO: (u32, u32) = (2160, 2160);

/// Saves a picture of a scene as soon as it has opened, without showing it. Tells how many seconds that took.
pub fn photo(file: &Path, options: &BTreeMap<String, String>, to: &Path) -> Result<f32> {
    gst::init()?;
    let wish = Wish {
        size: PHOTO,
        rate: 10,
        look: Look::default(),
        screen: None,
        options: options.clone(),
    };
    let scene = Scene::new(file, wish)?;
    let sink = gst_app::AppSink::builder()
        .caps(&"video/x-raw, format=RGBA".parse::<gst::Caps>()?)
        .sync(false)
        .max_buffers(1)
        .drop(true)
        .build();
    // The pictures belong to the player. Only what is drawn from them can be read.
    let draw = make("glshader")?;
    draw.set_property("fragment", format!("{HEAD}{SAME}"));
    let chain = [
        scene.feed().upcast(),
        make("glupload")?,
        make("glcolorconvert")?,
        draw,
        make("gldownload")?,
        sink.clone().upcast(),
    ];
    let pipeline = gst::Pipeline::new();
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    let bus = pipeline.bus().context("The pipeline has no bus")?;
    let mut talk = None;
    let taken = (|| {
        pipeline.set_state(gst::State::Ready)?;
        talk = scene.begin();
        pipeline.set_state(gst::State::Playing)?;
        let (mut last, mut seen) = (Instant::now(), Vec::new());
        loop {
            let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
                has_picture(bus.pop_filtered(&[gst::MessageType::Error]))?;
                ensure!(last.elapsed() < PATIENCE, "It does not start");
                continue;
            };
            last = Instant::now();
            let time = scene.running().unwrap_or_default().as_secs_f32();
            seen.push((time, brightness(&sample)?));
            if let Some(seconds) = opening(&seen) {
                save(&sample, to)?;
                return Ok(seconds);
            }
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    drop(scene);
    if let Some(talk) = talk {
        let _ = talk.join();
    }
    taken
}

/// From 0 to 255
fn brightness(sample: &gst::Sample) -> Result<f32> {
    let picture = sample.buffer().context("There is no picture in it")?;
    let picture = picture.map_readable()?;
    let (mut sum, mut count) = (0, 0);
    for pixel in picture.chunks_exact(4).step_by(37) {
        sum += pixel[..3].iter().copied().map(u64::from).sum::<u64>();
        count += 3;
    }
    Ok(sum as f32 / count.max(1) as f32)
}

/// A video as single pictures, as fast as they can be decoded
pub struct Video {
    pipeline: gst::Pipeline,
    bus: gst::Bus,
    /// Gets the pictures as they are in the file
    entry: gst::Pad,
    sink: gst_app::AppSink,
    pub length: gst::ClockTime,
}

/// What reads videos only gets what nobody else needs of the processor.
const PATIENT: gst::ClockTime = gst::ClockTime::from_seconds(120);

impl Video {
    /// `what` says how the pictures should be, like `format=Y444, width=640`.
    pub fn open(file: &Path, what: &str) -> Result<Self> {
        gst::init()?;
        let source = source(file)?;
        let convert = gst::ElementFactory::make("videoconvert")
            .property("n-threads", 4_u32)
            .property_from_str("dither", "none") // it adds noise to 10 bits too
            .build()?;
        let scale = gst::ElementFactory::make("videoscale")
            .property_from_str("method", "lanczos")
            .property("n-threads", 4_u32)
            .property("add-borders", false) // black ones, if its shape is only rounded
            .build()?;
        let what = format!("video/x-raw, pixel-aspect-ratio=1/1, {what}");
        let sink = gst_app::AppSink::builder()
            .caps(&what.parse::<gst::Caps>()?)
            .sync(false)
            .max_buffers(4)
            .build();
        let pipeline = gst::Pipeline::new();
        // In this order it only has to convert the small pictures, which takes a quarter of the processor time.
        pipeline.add_many([&source, &scale, &convert, sink.upcast_ref()])?;
        gst::Element::link_many([&scale, &convert, sink.upcast_ref()])?;
        let entry = scale.static_pad("sink");
        let entry = entry.context("videoscale has no sink")?;
        join(&source, entry.clone());
        let bus = pipeline.bus().context("The pipeline has no bus")?;
        let mut video = Self {
            pipeline,
            bus,
            entry,
            sink,
            length: gst::ClockTime::ZERO,
        };
        wait(&video.pipeline, &video.bus, PATIENT)?;
        let length = video.pipeline.query_duration::<gst::ClockTime>();
        video.length = length.context("It has no length")?;
        video.pipeline.set_state(gst::State::Playing)?;
        Ok(video)
    }

    /// The next picture with its place in the video
    pub fn next(&self) -> Result<Option<(gst::ClockTime, gst::Sample)>> {
        let Some(sample) = self.sample()? else {
            return Ok(None);
        };
        let segment = (sample.segment()).and_then(|all| all.downcast_ref::<gst::ClockTime>());
        let time = sample.buffer().and_then(|buffer| buffer.pts());
        let place = segment.and_then(|segment| segment.to_stream_time(time));
        Ok(Some((place.context("A picture has no time")?, sample)))
    }

    /// The next picture is the one that is there.
    pub fn go_to(&self, how: gst::SeekFlags, place: gst::ClockTime) -> Result<()> {
        Ok((self.pipeline).seek_simple(gst::SeekFlags::FLUSH | how, place)?)
    }

    fn sample(&self) -> Result<Option<gst::Sample>> {
        let sample = (self.sink).try_pull_sample(PATIENT);
        if sample.is_some() {
            return Ok(sample);
        }
        if let Some(message) = self.bus.pop_filtered(&[gst::MessageType::Error])
            && let gst::MessageView::Error(err) = message.view()
        {
            bail!("{}", err.error());
        }
        ensure!(self.sink.is_eos(), "It stops in the middle");
        Ok(None)
    }

    /// How many pictures a second the file says that it has. Some don't.
    pub fn rate(&self) -> Option<f64> {
        let caps = self.entry.current_caps()?;
        let rate: gst::Fraction = caps.structure(0)?.get("framerate").ok()?;
        (rate.numer() > 0).then(|| f64::from(rate.numer()) / f64::from(rate.denom()))
    }

    pub fn colors(&self) -> Option<gst_video::VideoColorimetry> {
        let caps = self.entry.current_caps()?;
        Some(gst_video::VideoInfo::from_caps(&caps).ok()?.colorimetry())
    }

    /// In pixels, if all of them were squares
    pub fn size(&self) -> Option<(u32, u32)> {
        let caps = self.entry.current_caps()?;
        let info = gst_video::VideoInfo::from_caps(&caps).ok()?;
        let wide = f64::from(info.par().numer()) / f64::from(info.par().denom());
        let width = (f64::from(info.width()) * wide).round() as u32;
        Some((width, info.height()))
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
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
    wait(pipeline, bus, gst::ClockTime::from_seconds(10))
}

fn wait(pipeline: &gst::Pipeline, bus: &gst::Bus, time: gst::ClockTime) -> Result<()> {
    let _ = pipeline.set_state(gst::State::Paused); // if that fails, the reason comes over the bus
    let news = bus.timed_pop_filtered(time, &FIRST);
    ensure!(has_picture(news)?, "It does not start");
    Ok(())
}

/// What the bus says once the first picture is there, or if there will be none
const FIRST: [gst::MessageType; 2] = [gst::MessageType::AsyncDone, gst::MessageType::Error];

fn has_picture(news: Option<gst::Message>) -> Result<bool> {
    match news.as_ref().map(|news| news.view()) {
        Some(gst::MessageView::Error(err)) => bail!("{}", err.error()),
        news => Ok(news.is_some()),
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
    // GStreamer 1.24 starts to read the file before its decoder is ready. If the processor is busy right then, what was read
    // gets lost and nothing ever comes. This is called before it reads.
    source.connect("source-setup", false, |values| {
        for part in values[0].get::<gst::Bin>().ok()?.children() {
            if part
                .factory()
                .is_some_and(|made| made.name() == "decodebin3")
            {
                let _ = part.set_state(gst::State::Paused);
            }
        }
        None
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

/// Where a video starts again, its first picture is due when the last one is over. For MP4 files GStreamer counts from the
/// picture that it read last, and they are saved in another order than they are shown in: it would be up to three too early.
fn close_gap(pad: &gst::Pad) {
    type Segment = gst::FormattedSegment<gst::ClockTime>;
    /// The segment as it goes on from here, when it starts without us, and when its last picture is over
    type Now = (
        Option<Segment>,
        Option<gst::ClockTime>,
        Option<gst::ClockTime>,
    );
    let now = Mutex::new(Now::default());
    let kinds =
        gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_BOTH | gst::PadProbeType::EVENT_FLUSH;
    pad.add_probe(kinds, move |_, info| {
        let mut now = now.lock().unwrap();
        let (segment, said, end) = &mut *now;
        if let (Some(buffer), Some(segment)) = (info.buffer(), segment.as_ref()) {
            let over = (buffer.pts()).map(|pts| pts + buffer.duration().unwrap_or_default());
            let over = over.map(|over| segment.stop().map_or(over, |stop| stop.min(over)));
            *end = over.and_then(|over| segment.to_running_time(over)).or(*end);
        }
        let mut changed = None;
        match info.event().map(|event| event.view()) {
            Some(gst::EventView::FlushStop(_)) => *now = Now::default(),
            Some(gst::EventView::Segment(event)) => {
                if let Some(new) = event.segment().downcast_ref::<gst::ClockTime>() {
                    let mut new = new.clone();
                    let base = new.base();
                    if let (Some(old), true) = (segment.as_ref(), base == *said) {
                        new.set_base(old.base()); // the same turn, told again
                    } else if end.is_some() {
                        new.set_base(*end);
                    }
                    let event = gst::event::Segment::builder(&new).seqnum(event.seqnum());
                    changed = Some(event.build());
                    (*segment, *said) = (Some(new), base);
                }
            }
            // A picture was late. The decoder skips the next ones if that is after them, and counts without us.
            Some(gst::EventView::Qos(event)) => {
                let (kind, proportion, late, time) = event.get();
                let ours = segment.as_ref().and_then(|segment| segment.base());
                if let (Some(time), Some(ours), Some(said)) = (time, ours, *said) {
                    let time = (time + said).saturating_sub(ours);
                    let event = gst::event::Qos::builder(kind, proportion, late).timestamp(time);
                    changed = Some(event.build());
                }
            }
            _ => {}
        }
        if let Some(event) = changed {
            info.data = Some(gst::PadProbeData::Event(event));
        }
        gst::PadProbeReturn::Ok
    });
}

/// The way from a decoded picture to one with its look, as large as the screen
struct Drawing {
    chain: Vec<gst::Element>,
    /// A scene has none.
    limit: Option<gst::Element>,
    entry: gst::Pad,
    paint: Arc<Mutex<Paint>>,
}

fn make(name: &str) -> Result<gst::Element, gst::glib::BoolError> {
    gst::ElementFactory::make(name).build()
}

/// Leaves out pictures if more than `most` come in a second.
fn at_most(most: i32) -> Result<gst::Element> {
    let rate = make("videorate")?;
    rate.set_property("drop-only", true);
    rate.set_property("max-rate", most);
    // It ends the whole program if a picture doesn't say how long it lasts and the file has no frame rate.
    // shortcut: slowed down, such a video gets no pictures in between. That needs the time of the next one.
    let way_in = rate.static_pad("sink").context("There is no way in")?;
    way_in.add_probe(gst::PadProbeType::BUFFER, |_, info| {
        if let Some(picture) = info.buffer_mut().filter(|one| one.duration().is_none()) {
            picture.make_mut().set_duration(gst::ClockTime::NSECOND);
        }
        gst::PadProbeReturn::Ok
    });
    Ok(rate)
}

/// A picture that stays as long as it is wanted. It becomes red, green and blue before: glcolorconvert takes everything else
/// for a video that counts from 16 to 235, and a JPEG counts from 0 to 255.
/// shortcut: some videos do that too and get too much contrast, for example from a GoPro. They need a shader for their
/// planes, and GStreamer 1.24 doesn't even say so if they are in an MP4 file.
fn freeze() -> Result<Vec<gst::Element>> {
    Ok(vec![
        make("videoconvert")?,
        only("video/x-raw, format=RGBA")?,
        make("imagefreeze")?,
        only("video/x-raw(ANY), framerate=60/1")?,
    ])
}

fn drawing(wallpaper: &Wallpaper, graphics: &Graphics, size: (u32, u32)) -> Result<Drawing> {
    let mut chain = Vec::new();
    if !wallpaper.moving {
        chain.extend(freeze()?);
    }
    let mut limit = None;
    if !wallpaper.is_scene() {
        let rate = limit.insert(at_most(in_video(most(graphics), wallpaper.look.speed))?);
        chain.push(rate.clone());
    }
    let upload = make("glupload")?;
    chain.extend([upload.clone(), make("glcolorconvert")?]);

    let draw = |code: &str, size: (u32, u32)| -> Result<[gst::Element; 2]> {
        let shader = make("glshader")?;
        shader.set_property("fragment", format!("{HEAD}{code}"));
        Ok([shader, only(&drawn(size))?])
    };
    let screen = pixels(size, graphics);
    let (mut blur, mut sizes) = (Vec::new(), Vec::new());
    if wallpaper.look.blur > 0.0 {
        for code in [SHRINK, BLUR, BLUR] {
            let [shader, only] = draw(code, screen)?;
            blur.push(shader.clone());
            sizes.push(only.clone());
            chain.extend([shader, only]);
        }
    }
    let [wide, only_wide] = draw(WIDTH, screen)?;
    let [high, only_high] = draw(SHADER, screen)?;
    sizes.push(only_wide.clone());
    chain.extend([wide.clone(), only_wide, high.clone(), only_high]);

    let paint = Arc::new(Mutex::new(Paint {
        shaders: [wide, high],
        blur,
        sizes,
        video: size,
        real: size,
        pixels: (0, 0),
        screen,
        look: wallpaper.look,
        fade: 0.0,
        part: 1.0,
    }));
    paint.lock().unwrap().set();
    // The size of the video is only known once it runs.
    let known = paint.clone();
    let entry = upload.static_pad("sink").context("glupload has no sink")?;
    entry.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        let size = info.event().and_then(|event| match event.view() {
            gst::EventView::Caps(event) => {
                let caps = event.caps().structure(0)?;
                let ratio = caps.get::<gst::Fraction>("pixel-aspect-ratio");
                let ratio = ratio.map_or(1.0, |r| f64::from(r.numer()) / f64::from(r.denom()));
                let size = (caps.get::<i32>("width"), caps.get::<i32>("height"));
                Some((size.0.ok()? as u32, size.1.ok()? as u32, ratio))
            }
            _ => None,
        });
        if let Some((width, height, ratio)) = size {
            let mut paint = known.lock().unwrap();
            paint.video = ((f64::from(width) * ratio) as u32, height);
            paint.real = (width, height);
            paint.set();
        }
        gst::PadProbeReturn::Ok
    });
    Ok(Drawing {
        chain,
        limit,
        entry,
        paint,
    })
}

/// So many pictures an Nvidia card decodes ahead. In a 4K video, a whole one can take it as long as five that only say what
/// changed, and until it is there the wallpaper would stand still.
const AHEAD: u32 = 6;

/// They wait where the decoder makes them. As textures they would come while others are drawn, and for that the driver waits
/// actively: three times the work for the processor. Drawn by anything else, hardly any picture came in time.
fn ahead(display: &GLDisplayWayland) -> Result<Vec<gst::Element>> {
    static NVIDIA: OnceLock<bool> = OnceLock::new();
    let Ok(to_texture) = make("cudadownload") else {
        return Ok(Vec::new());
    };
    if !NVIDIA.get_or_init(|| who_draws(display).is_some_and(|who| who.contains("NVIDIA"))) {
        return Ok(Vec::new());
    }
    let queue = make("queue")?;
    queue.set_property("max-size-buffers", AHEAD);
    queue.set_property("max-size-bytes", 0_u32);
    queue.set_property("max-size-time", 0_u64);
    Ok(vec![queue, to_texture])
}

/// From the file or the scene to the screen
fn fill(
    pipeline: gst::Pipeline,
    scene: Option<&Scene>,
    wallpaper: &Wallpaper,
    graphics: &Graphics,
    target: &Target,
    display: &GLDisplayWayland,
) -> Result<Film> {
    let Drawing {
        mut chain,
        limit,
        entry,
        paint,
    } = drawing(wallpaper, graphics, target.size)?;
    let pace = limit.map(|limit| (limit, Smooth::new(most(graphics))));
    if let Some((_, smooth)) = &pace {
        chain.push(smooth.clone().upcast());
    }
    let sink = make("glimagesinkelement")?;
    sink.set_property("ignore-alpha", false);
    sink.set_property("force-aspect-ratio", false); // the shader fits it already
    chain.push(sink.clone());
    if let Some(scene) = scene {
        // Every picture is drawn as soon as it comes, also the same one once more.
        sink.set_property("sync", false);
        sink.set_property("qos", false);
        chain.insert(0, scene.feed().upcast());
    } else if wallpaper.moving && !graphics.processor {
        chain.splice(0..0, ahead(display)?);
    }
    pipeline.add_many(&chain)?;
    gst::Element::link_many(&chain)?;
    if scene.is_none() {
        let source = source(Path::new(&wallpaper.file))?;
        pipeline.add(&source)?;
        let way_in = chain[0].static_pad("sink").context("There is no way in")?;
        close_gap(&way_in);
        join(&source, way_in);
    }

    let overlay = (sink.dynamic_cast_ref::<gst_video::VideoOverlay>())
        .context("glimagesink can't draw into the desktop")?;
    // SAFETY: the surface belongs to the connection that GStreamer gets, and `Screen` keeps it until the player is gone.
    unsafe { overlay.set_window_handle(target.surface.id().as_ptr() as usize) };
    let (width, height) = target.size;
    overlay.set_render_rectangle(0, 0, width as i32, height as i32)?;

    let film = Film {
        pipeline,
        paint,
        pace,
        entry,
        sink,
        length: None,
        looping: None,
        viewport: None,
    };
    give_display(&film.bus()?, display);
    Ok(film)
}

/// All films draw with the same one, see [`display`].
fn give_display(bus: &gst::Bus, display: &GLDisplayWayland) {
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
}

/// A picture of this size on the graphics card
fn drawn((width, height): (u32, u32)) -> String {
    format!(
        "video/x-raw(memory:GLMemory), format=RGBA, width={width}, height={height}, pixel-aspect-ratio=1/1"
    )
}

fn resize(only: &gst::Element, size: (u32, u32)) {
    let caps = drawn(size).parse::<gst::Caps>();
    only.set_property("caps", caps.expect("it was fine with another size"));
}

/// Lets only this kind of picture through, so the ones before it have to make it.
fn only(caps: &str) -> Result<gst::Element> {
    Ok(gst::ElementFactory::make("capsfilter")
        .property("caps", caps.parse::<gst::Caps>()?)
        // After `resize`, the picture that is on its way still has the old size.
        .property_from_str("caps-change-mode", "delayed")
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

    /// The same way as the shaders
    #[test]
    fn the_mouse_is_where_it_is_seen() {
        let (screen, wide) = ((1920, 1080), (4000, 1000));
        let fill = Look::default();
        let at = |place, picture, look: &Look| on_picture(place, picture, screen, look);
        assert_eq!(at((0.25, 0.75), screen, &fill), Some((0.25, 0.75)));
        // Its sides are not seen: 4 to 1 on a screen of 16 to 9.
        let (x, y) = at((0.0, 0.5), wide, &fill).unwrap();
        assert!((x - 5.0 / 18.0).abs() < 1e-6 && y == 0.5, "{x}");
        let left = Look { x: 0.0, ..fill };
        assert_eq!(at((0.0, 0.5), wide, &left), Some((0.0, 0.5)));
        // All of it, with black above and below
        let fit = Fit::Whole;
        let whole = Look { fit, ..fill };
        assert_eq!(at((1.0, 0.5), wide, &whole), Some((1.0, 0.5)));
        assert_eq!(at((1.0, 0.1), wide, &whole), None);
        let (_, y) = at((1.0, 0.3), wide, &whole).unwrap();
        assert!((y - 0.05).abs() < 1e-6, "{y}");
        let zoom = 2.0;
        let near = Look { zoom, ..fill };
        assert_eq!(at((0.0, 1.0), screen, &near), Some((0.25, 0.75)));
        let mirror = Look {
            mirror: true,
            ..near
        };
        assert_eq!(at((0.0, 1.0), screen, &mirror), Some((0.75, 0.75)));
    }

    #[test]
    fn a_gentle_blur_keeps_the_pixels() {
        let (video, screen) = ((3840, 2160), (2560, 1440));
        let size = |blur| {
            let look = Look {
                blur,
                ..Look::default()
            };
            blurred(video, screen, &look)
        };
        assert_eq!([size(0.01), size(0.13)], [screen; 2]);
        assert_eq!(size(0.2), (1280, 720));
        assert_eq!([size(0.3), size(1.0)], [(640, 360); 2]);
        // Never more than the video has
        assert_eq!(blurred((1280, 720), screen, &Look::default()), (1280, 720));
        let near = Look {
            zoom: 4.0,
            ..Look::default()
        };
        assert_eq!(blurred(video, screen, &near), video);
    }

    /// The pictures of three turns, as (its place in the video, when it is due). And what the decoder hears in the third one
    /// about a picture that was late after 1000 ms.
    fn three_turns(video: &Path) -> (Vec<(u64, u64)>, u64) {
        let pipeline = gst::Pipeline::new();
        let source = source(video).unwrap();
        let sink = gst::ElementFactory::make("fakesink")
            .property("sync", true)
            .build()
            .unwrap();
        pipeline.add_many([&source, &sink]).unwrap();
        let entry = sink.static_pad("sink").unwrap();
        close_gap(&entry);
        let (send, pictures) = mpsc::channel();
        entry.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            let segment = pad.sticky_event::<gst::event::Segment>(0).unwrap();
            let segment = segment.segment().downcast_ref::<gst::ClockTime>().unwrap();
            let time = info.buffer().unwrap().pts().unwrap();
            let place = segment.to_stream_time(time).unwrap();
            let due = segment.to_running_time(time).unwrap();
            let _ = send.send((place.mseconds(), due.mseconds()));
            gst::PadProbeReturn::Ok
        });
        join(&source, entry.clone());
        let bus = pipeline.bus().unwrap();
        wait_for_picture(&pipeline, &bus).unwrap();
        let again = |flags| {
            seek(
                &pipeline,
                flags | gst::SeekFlags::SEGMENT,
                gst::ClockTime::ZERO,
                1.0,
            )
        };
        again(gst::SeekFlags::FLUSH).unwrap();
        while pictures.try_recv().is_ok() {} // from before the seek
        pipeline.set_state(gst::State::Playing).unwrap();
        let start = std::time::Instant::now();
        let mut seen = Vec::new();
        while seen.len() < 24 {
            // The file is read ahead of what is shown.
            if (bus.pop_filtered(&[gst::MessageType::SegmentDone])).is_some() {
                again(gst::SeekFlags::empty()).unwrap();
            }
            if let Ok(picture) = pictures.recv_timeout(Duration::from_millis(20)) {
                seen.push(picture);
                seen.dedup(); // the first one can come twice
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{seen:?}");
        }
        // The decoder skips pictures that are late, so it has to hear about them in its own time.
        let (send, heard) = mpsc::channel();
        let decoder = entry.peer().unwrap();
        decoder.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
            if let Some(gst::EventView::Qos(event)) = info.event().map(|event| event.view()) {
                let _ = send.send(event.get().3.unwrap().mseconds());
            }
            gst::PadProbeReturn::Ok
        });
        let late = gst::ClockTime::from_mseconds(1000);
        let late = gst::event::Qos::builder(gst::QOSType::Underflow, 1.0, 0).timestamp(late);
        entry.push_event(late.build());
        let heard = heard.recv_timeout(Duration::from_secs(1)).unwrap();
        pipeline.set_state(gst::State::Null).unwrap();
        (seen, heard)
    }

    /// In this file, like in most, the pictures are saved in another order than they are shown in.
    #[test]
    fn a_loop_keeps_the_time() {
        gst::init().unwrap();
        decode_with(true, &mut Vec::new());
        let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/loop.mp4");
        let expected: Vec<_> = (0..24).map(|i| (i % 8 * 50, i * 50)).collect();
        let (pictures, heard) = three_turns(&video);
        assert_eq!(pictures, expected);
        assert_eq!(heard, 700); // it is 150 ms too early each time
    }

    #[test]
    fn a_video_starts_while_the_processor_is_busy() {
        gst::init().unwrap();
        let source = source(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/loop.mp4")).unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&source, &sink]).unwrap();
        join(&source, sink.static_pad("sink").unwrap());
        // The file is being read, and the thread that starts everything has to wait before it gets to the decoder. Other tests
        // wait there too meanwhile.
        let states = gst::DebugCategory::get("GST_STATES").unwrap();
        gst::log::remove_default_log_function(); // the terminal should not get all of that
        let log = gst::log::add_log_function(|_, _, _, _, _, object, message| {
            let object = object.map(|object| object.to_string()).unwrap_or_default();
            let what = message.get().unwrap_or_default();
            if object.contains("decodebin3") && what.contains("desired next PAUSED") {
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        states.set_threshold(gst::DebugLevel::Info);
        let started = wait_for_picture(&pipeline, &pipeline.bus().unwrap());
        states.reset_threshold();
        gst::log::remove_log_function(log);
        gst::log::add_log_function(gst::log::log_default);
        pipeline.set_state(gst::State::Null).unwrap();
        started.unwrap();
    }

    /// Browsers record WebM files like that.
    #[test]
    fn a_picture_may_not_say_how_long_it_lasts() {
        gst::init().unwrap();
        let caps = "video/x-raw, format=RGBA, width=1, height=1, framerate=0/1";
        let source = gst_app::AppSrc::builder()
            .caps(&caps.parse().unwrap())
            .format(gst::Format::Time)
            .build();
        let sink = gst_app::AppSink::builder().sync(false).build();
        let pipeline = gst::Pipeline::new();
        let chain = [
            source.clone().upcast(),
            at_most(60).unwrap(),
            sink.clone().upcast(),
        ];
        pipeline.add_many(&chain).unwrap();
        gst::Element::link_many(&chain).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let times = [0, 33, 67, 100].map(gst::ClockTime::from_mseconds);
        for time in times {
            let mut picture = gst::Buffer::from_slice([0_u8; 4]);
            picture.get_mut().unwrap().set_pts(time);
            source.push_buffer(picture).unwrap();
        }
        source.end_of_stream().unwrap();
        let seen = std::iter::from_fn(|| sink.pull_sample().ok());
        let seen: Vec<_> = seen
            .map(|one| one.buffer().unwrap().pts().unwrap())
            .collect();
        pipeline.set_state(gst::State::Null).unwrap();
        assert_eq!(seen, times);
    }

    /// The graphics card takes everything but red, green and blue for a video, which counts from 16 to 235.
    #[test]
    fn a_jpeg_keeps_its_contrast() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let caps =
            "video/x-raw, format=Y444, width=32, height=32, framerate=0/1, colorimetry=1:4:0:0";
        let from = gst_app::AppSrc::builder()
            .caps(&caps.parse().unwrap())
            .format(gst::Format::Time)
            .build();
        let to = gst_app::AppSink::builder().sync(false).build();
        let mut chain = vec![from.clone().upcast()];
        chain.extend(freeze().unwrap());
        chain.push(to.clone().upcast());
        pipeline.add_many(&chain).unwrap();
        gst::Element::link_many(&chain).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let line = [[5_u8; 16], [250; 16]].concat();
        let picture = [line.repeat(32), vec![128; 32 * 32 * 2]].concat();
        from.push_buffer(gst::Buffer::from_slice(picture)).unwrap();
        from.end_of_stream().unwrap();
        let sample = to.try_pull_sample(gst::ClockTime::from_seconds(5));
        pipeline.set_state(gst::State::Null).unwrap();
        let sample = sample.unwrap();
        let caps = sample.caps().unwrap().structure(0).unwrap();
        assert_eq!(caps.get::<&str>("format"), Ok("RGBA"));
        let picture = sample.buffer().unwrap().map_readable().unwrap();
        for (x, bright) in [(3, 5), (28, 250)] {
            let pixel = &picture[x * 4..x * 4 + 3];
            assert!(
                pixel.iter().all(|part| part.abs_diff(bright) < 4),
                "{pixel:?}"
            );
        }
    }

    /// Videos count from 16 to 235, photos from 0 to 255.
    #[test]
    fn a_photo_is_as_bright_as_the_video() {
        gst::init().unwrap();
        let to =
            std::env::temp_dir().join(format!("kosmicengine-photo-{}.jpg", std::process::id()));
        for (caps, dark, bright) in [
            ("format=RGBA", [0_u8; 4].as_slice(), [255; 4].as_slice()),
            ("format=UYVY, colorimetry=bt709", &[128, 16], &[128, 235]),
            ("format=UYVY, colorimetry=bt601", &[128, 16], &[128, 235]),
        ] {
            let line = [dark.repeat(16), bright.repeat(16)].concat();
            let picture = gst::Buffer::from_slice(line.repeat(32));
            let caps = format!("video/x-raw, width=32, height=32, framerate=0/1, {caps}");
            let sample = gst::Sample::builder().buffer(&picture);
            save(&sample.caps(&caps.parse().unwrap()).build(), &to).unwrap();
            let photo = image::open(&to).unwrap().to_rgb8();
            let seen = [3, 28].map(|x| photo.get_pixel(x, 16).0);
            assert!(seen[0].iter().all(|part| *part < 3), "{caps}: {seen:?}");
            assert!(seen[1].iter().all(|part| *part > 252), "{caps}: {seen:?}");
        }
        std::fs::remove_file(to).unwrap();
    }

    #[test]
    fn a_pause_stops_both_turns() {
        gst::init().unwrap();
        let films = [true, false].map(|runs| (gst::Pipeline::new(), runs));
        let mut turns = Turns {
            paused: false,
            films: films.into(),
        };
        let states = |turns: &Turns| {
            let films = turns.films.iter();
            let states = films.map(|(film, _)| film.state(gst::ClockTime::from_seconds(5)).1);
            states.collect::<Vec<_>>()
        };
        use gst::State::{Null, Paused, Playing};
        turns.pause(false);
        assert_eq!(states(&turns), [Playing, Paused]);
        turns.pause(true);
        turns.run(1, true); // its turn comes in the middle of a game
        assert_eq!(states(&turns), [Paused, Paused]);
        turns.pause(false);
        assert_eq!(states(&turns), [Playing, Playing]);
        turns.run(0, false);
        assert_eq!(states(&turns), [Paused, Playing]);
        for (film, _) in &turns.films {
            film.set_state(Null).unwrap();
        }
    }

    #[test]
    fn the_end_fades_into_the_start() {
        let look = |loop_fade, speed| Look {
            loop_fade,
            speed,
            ..Look::default()
        };
        assert_eq!(loop_fade(&look(1.0, 1.0), 10.0), 1.0);
        assert_eq!(loop_fade(&look(1.0, 0.5), 10.0), 0.5); // still a second for the one who looks
        assert_eq!(loop_fade(&look(3.0, 1.0), 6.0), 1.5);
        let parts = [0.0, 0.5, 1.0, 5.0, 9.5, 10.0, 10.1].map(|place| part(place, 10.0, 1.0));
        assert_eq!(parts, [0.0, 0.5, 1.0, 1.0, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_scene_is_as_fast_as_its_screen() {
        let limit = |fps| Graphics {
            fps,
            ..Graphics::default()
        };
        assert_eq!(rate(179.999, &limit(Graphics::MOST_FPS)), 180); // no limit
        assert_eq!(rate(59.94, &limit(90)), 60);
        assert_eq!(rate(143.9, &limit(30)), 30);
    }

    #[test]
    fn a_time_goes_around_like_the_video() {
        let seconds = |seconds| gst::ClockTime::from_seconds_f32(seconds);
        assert_eq!(around(seconds(2.0), seconds(3.5)), seconds(2.0));
        assert_eq!(around(seconds(4.0), seconds(3.5)), seconds(0.5));
        assert_eq!(around(seconds(3.5), seconds(3.5)), seconds(0.0));
        assert_eq!(around(seconds(2.0), seconds(0.0)), seconds(2.0)); // a picture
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
