// SPDX-License-Identifier: GPL-3.0-only

//! The colors of a video on their way to the AI and back

use anyhow::{Context, Result};
use image::{ImageBuffer, Luma, RgbImage, imageops::thumbnail};

/// How a video stores its colors: as brightness, and two differences to it that four pixels share. The AI wants red, green and
/// blue. GStreamer is up to three of 255 steps off on the way there, and what it adds on the way back does not make that good.
///
/// All numbers have 10 bits here, whatever the video has: first the brightness, then both differences.
#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    /// How much of the brightness is red and blue
    red: f32,
    blue: f32,
    /// Where black is, how far white is from it, and how far the differences go
    black: f32,
    white: f32,
    most: f32,
    /// How far one of 255 steps goes
    step: f32,
    /// What GStreamer calls it
    pub name: String,
}

/// No difference at all
const GRAY: f32 = 512.0;

impl Colors {
    pub fn new(colors: &gst_video::VideoColorimetry) -> Self {
        let (red, blue) = colors.matrix().kr_kb().unwrap_or((0.2126, 0.0722));
        let full = colors.range() == gst_video::VideoColorRange::Range0_255;
        let (black, white, most, step) = if full {
            (0.0, 1023.0, 1023.0, 1023.0 / 255.0)
        } else {
            (64.0, 876.0, 896.0, 4.0)
        };
        Self {
            red: red as f32,
            blue: blue as f32,
            black,
            white,
            most,
            step,
            name: colors.to_string(),
        }
    }

    /// A picture exactly as it is in the file. GStreamer would make 498 of 124, and not 496.
    pub fn ten(&self, sample: &gst::Sample) -> Result<Vec<u8>> {
        let info = gst_video::VideoInfo::from_caps(sample.caps().context("It has no size")?)?;
        let picture = sample.buffer().context("A picture is empty")?;
        let picture = picture.map_readable()?;
        let mut ten = Vec::with_capacity(info.size() * 2);
        for plane in 0..3 {
            let (width, height) = (info.comp_width(plane), info.comp_height(plane));
            let at = plane as usize;
            // GStreamer fills up the rows.
            let rows = picture[info.offset()[at]..].chunks(info.stride()[at] as usize);
            let rows = rows.take(height as usize);
            if info.comp_depth(0) > 8 {
                rows.for_each(|row| ten.extend_from_slice(&row[..width as usize * 2]));
                continue;
            }
            let (from, to) = if plane == 0 {
                (0.0, 0.0)
            } else {
                (128.0, GRAY)
            };
            let number = |eight: u8| (to + (f32::from(eight) - from) * self.step).round() as u16;
            let numbers: [[u8; 2]; 256] = std::array::from_fn(|at| number(at as u8).to_le_bytes());
            for row in rows {
                ten.extend(
                    row[..width as usize]
                        .iter()
                        .flat_map(|at| numbers[usize::from(*at)]),
                );
            }
        }
        Ok(ten)
    }

    pub fn rgb(&self, ten: &[u8], width: usize) -> Vec<u8> {
        let ten = ten.as_chunks::<2>().0;
        let (light, rest) = ten.split_at(ten.len() / 3 * 2);
        let (blues, reds) = rest.split_at(rest.len() / 2);
        let number = |ten: &[u8; 2]| f32::from(u16::from_le_bytes(*ten));
        let mut rgb = Vec::with_capacity(light.len() * 3);
        for (y, row) in light.chunks_exact(width).enumerate() {
            let from = y / 2 * (width / 2);
            let colors = blues[from..].iter().zip(&reds[from..]);
            for (two, (blue, red)) in row.chunks_exact(2).zip(colors) {
                let r = 2.0 * (1.0 - self.red) * (number(red) - GRAY) / self.most;
                let b = 2.0 * (1.0 - self.blue) * (number(blue) - GRAY) / self.most;
                let g = -(self.red * r + self.blue * b) / (1.0 - self.red - self.blue);
                for light in two {
                    let light = (number(light) - self.black) / self.white;
                    // `as` stops at 0 and 255.
                    rgb.extend([r, g, b].map(|color| ((light + color) * 255.0).round() as u8));
                }
            }
        }
        rgb
    }

    pub fn planes(&self, rgb: &[u8], width: usize) -> Vec<u8> {
        let pixels = rgb.as_chunks::<3>().0;
        let ten = |value: f32| (value.round() as u16).min(1023).to_le_bytes();
        let light = |pixel: &[u8; 3]| {
            let [r, g, b] = pixel.map(f32::from);
            (self.red * r + (1.0 - self.red - self.blue) * g + self.blue * b) / 255.0
        };
        let mut planes = Vec::with_capacity(rgb.len());
        planes.extend(
            pixels
                .iter()
                .flat_map(|pixel| ten(self.black + self.white * light(pixel))),
        );
        for (color, part) in [(2, self.blue), (0, self.red)] {
            for rows in pixels.chunks_exact(width * 2) {
                let (up, down) = rows.split_at(width);
                let four = up.as_chunks::<2>().0.iter().zip(down.as_chunks::<2>().0);
                planes.extend(four.flat_map(|(up, down)| {
                    let four = up.iter().chain(down);
                    let differences =
                        four.map(|pixel| f32::from(pixel[color]) / 255.0 - light(pixel));
                    ten(GRAY + self.most * differences.sum::<f32>() / (8.0 * (1.0 - part)))
                }));
            }
        }
        planes
    }
}

/// A picture of the size `from` made small. All that are compared have to come from here: each way to do it gives other edges.
pub fn smaller(ten: &[u8], from: (u32, u32), to: (u32, u32)) -> Result<Vec<u8>> {
    let numbers = ten.as_chunks::<2>().0.iter();
    let numbers: Vec<u16> = numbers.map(|ten| u16::from_le_bytes(*ten)).collect();
    let (light, rest) = numbers.split_at(numbers.len() / 3 * 2);
    let (blue, red) = rest.split_at(rest.len() / 2);
    let half = |size: (u32, u32)| (size.0 / 2, size.1 / 2);
    let mut small = Vec::new();
    for (plane, from, to) in [
        (light, from, to),
        (blue, half(from), half(to)),
        (red, half(from), half(to)),
    ] {
        let plane = ImageBuffer::<Luma<u16>, _>::from_raw(from.0, from.1, plane.to_vec());
        let plane = thumbnail(&plane.context("A picture has another size")?, to.0, to.1);
        small.extend(plane.iter().flat_map(|number| number.to_le_bytes()));
    }
    Ok(small)
}

/// 8 bits for each number that has 10
pub fn eight(ten: &[u8]) -> Vec<u8> {
    let numbers = ten.as_chunks::<2>().0.iter();
    numbers
        .map(|ten| ((u16::from_le_bytes(*ten) + 2) >> 2).min(255) as u8)
        .collect()
}

/// What the way to the AI and back takes from a picture: colors beyond red, green and blue, and two of its ten bits
pub fn lost(colors: &Colors, ten: &[u8], width: usize) -> Vec<i16> {
    let number = |ten: &[u8; 2]| u16::from_le_bytes(*ten) as i16;
    let back = colors.planes(&colors.rgb(ten, width), width);
    let both = ten.as_chunks().0.iter().zip(back.as_chunks().0);
    both.map(|(ten, back)| number(ten) - number(back)).collect()
}

/// A picture that the AI drew, with what the two pictures it is between had lost
pub fn whole(colors: &Colors, rgb: &RgbImage, [one, other]: [&[i16]; 2], part: f32) -> Vec<u8> {
    let mut ten = colors.planes(rgb, rgb.width() as usize);
    for ((ten, one), other) in ten.as_chunks_mut().0.iter_mut().zip(one).zip(other) {
        let lost = f32::from(*one) * (1.0 - part) + f32::from(*other) * part;
        let all = f32::from(u16::from_le_bytes(*ten)) + lost.round();
        *ten = (all.clamp(0.0, 1023.0) as u16).to_le_bytes();
    }
    ten
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Brightness for 4 x 2 pixels, and the differences for both halves of them
    fn picture(light: [u16; 8], blue: [u16; 2], red: [u16; 2]) -> Vec<u8> {
        let all = light.into_iter().chain(blue).chain(red);
        all.flat_map(u16::to_le_bytes).collect()
    }

    fn numbers(ten: &[u8]) -> Vec<u16> {
        let numbers = ten.as_chunks().0.iter();
        numbers.map(|ten| u16::from_le_bytes(*ten)).collect()
    }

    #[test]
    fn a_picture_gets_back_what_it_lost_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors = Colors::new(&"bt709".parse().unwrap());
        // A dark red that no screen can show beside an even gray, then the same a bit brighter
        let light = |red: u16, gray: u16| [red, red, gray, gray, red, red, gray, gray];
        let one = picture(light(133, 501), [401, 512], [803, 512]);
        let other = picture(light(141, 509), [401, 512], [803, 512]);
        let rgb = |ten: &[u8]| RgbImage::from_raw(4, 2, colors.rgb(ten, 4)).unwrap();
        assert_ne!(colors.planes(&rgb(&one), 4), one);
        let lost = [&one, &other].map(|ten| lost(&colors, ten, 4));
        assert_eq!(whole(&colors, &rgb(&one), [&lost[0], &lost[1]], 0.0), one);
        assert_eq!(
            whole(&colors, &rgb(&other), [&lost[0], &lost[1]], 1.0),
            other
        );
    }

    #[test]
    fn colors_stay_the_same_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors = Colors::new(&"bt709".parse().unwrap());
        // Each color for four pixels: so many share the differences.
        let all = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 255],
            [0, 0, 0],
            [120, 80, 200],
        ];
        let row: Vec<u8> = all
            .iter()
            .flat_map(|color| [*color, *color])
            .flatten()
            .collect();
        let rgb = [row.clone(), row].concat();
        let back = colors.rgb(&colors.planes(&rgb, 12), 12);
        assert_eq!(back.len(), rgb.len());
        for (one, other) in back.iter().zip(&rgb) {
            assert!(one.abs_diff(*other) <= 1, "{back:?}");
        }
    }

    #[test]
    fn colors_are_the_same_after_going_there_and_back() {
        gst::init().unwrap();
        for name in ["bt709", "bt601", "bt2020", "1:4:0:0"] {
            let colors = Colors::new(&name.parse().unwrap());
            // Only colors that exist in all of them, others are cut off. Beside each other they stay apart.
            for (blue, red) in [(0, 0), (-72, 48), (88, -32), (0, 128), (-112, 0)] {
                for light in 320..720 {
                    let light = [
                        light,
                        light + 9,
                        light + 30,
                        light,
                        light + 2,
                        light,
                        light,
                        light + 5,
                    ];
                    let [blue, red] = [blue, red].map(|color| [512, (512 + color) as u16]);
                    let old = picture(light, blue, red);
                    let back = colors.planes(&colors.rgb(&old, 4), 4);
                    for (old, new) in numbers(&old).iter().zip(numbers(&back)) {
                        assert!(old.abs_diff(new) <= 3, "{name}: {old} is {new}");
                    }
                }
            }
        }
        let color = |colors: &Colors, [light, blue, red]: [u16; 3]| {
            let rgb = colors.rgb(&picture([light; 8], [blue; 2], [red; 2]), 4);
            [rgb[0], rgb[1], rgb[2]]
        };
        let colors = Colors::new(&"bt709".parse().unwrap());
        assert_eq!(color(&colors, [64, 512, 512]), [0, 0, 0]);
        assert_eq!(color(&colors, [940, 512, 512]), [255, 255, 255]);
        assert_eq!(color(&colors, [252, 408, 960]), [255, 1, 0]);
        let full = Colors::new(&"1:4:0:0".parse().unwrap());
        assert_eq!(color(&full, [0, 512, 512]), [0, 0, 0]);
        assert_eq!(color(&full, [1023, 512, 512]), [255, 255, 255]);
    }

    #[test]
    fn a_small_picture_is_the_mean_of_the_large_one() {
        // 8 x 4 pixels: each two beside each other are 20 apart, and so are the differences.
        let light = (0..32).map(|at| 300 + at / 8 * 40 + at % 2 * 20);
        let blue = (0..8).map(|at| 500 + at % 2 * 20);
        let all: Vec<u16> = light.chain(blue).chain([700; 8]).collect();
        let large: Vec<u8> = all.iter().flat_map(|number| number.to_le_bytes()).collect();
        let small = numbers(&smaller(&large, (8, 4), (4, 2)).unwrap());
        assert_eq!(
            small,
            [[330; 4], [410; 4]]
                .as_flattened()
                .iter()
                .copied()
                .chain([510; 2])
                .chain([700; 2])
                .collect::<Vec<_>>()
        );
        // The same color stays what it is, whatever the sizes are.
        let even = [[400_u16; 1364 * 2].as_slice(), &[612; 1364]].concat();
        let even: Vec<u8> = even
            .iter()
            .flat_map(|number| number.to_le_bytes())
            .collect();
        let small = numbers(&smaller(&even, (1364, 2), (640, 2)).unwrap());
        assert_eq!(small.len(), 640 * 3);
        assert!(small[..1280].iter().all(|light| *light == 400));
        assert!(small[1280..].iter().all(|color| *color == 612));
    }

    #[test]
    fn all_255_steps_are_used_if_the_video_uses_them() {
        gst::init().unwrap();
        for (range, white, blue) in [("1:4:0:0", 1023, 1021), ("2:4:0:0", 940, 960)] {
            let caps = format!("video/x-raw, format=I420, width=4, height=2, colorimetry={range}");
            let (bright, most) = if white == 1023 {
                (255, 255)
            } else {
                (235, 240)
            };
            let picture = [[bright; 8].as_slice(), &[128, most, 0, 0, 128, 128, 0, 0]].concat();
            let sample = gst::Sample::builder()
                .caps(&caps.parse().unwrap())
                .buffer(&gst::Buffer::from_mut_slice(picture))
                .build();
            let ten = Colors::new(&range.parse().unwrap()).ten(&sample).unwrap();
            let all = [[white; 8].as_slice(), &[512, blue, 512, 512]].concat();
            assert_eq!(numbers(&ten), all, "{range}");
        }
    }
}
