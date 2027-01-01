// SPDX-License-Identifier: GPL-3.0-only

//! The colors of a video on their way to the AI and back

/// How a video stores its colors: as brightness and two differences to it. The AI wants red, green and blue. GStreamer is up
/// to three of 255 steps off on the way there, and what it adds on the way back does not make that good.
#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    /// How much of the brightness is red and blue
    red: f32,
    blue: f32,
    /// Where black is, how far white is from it, and how far the differences go
    black: f32,
    white: f32,
    most: f32,
    /// What GStreamer calls it
    pub name: String,
}

impl Colors {
    pub fn new(colors: &gst_video::VideoColorimetry) -> Self {
        let (red, blue) = colors.matrix().kr_kb().unwrap_or((0.2126, 0.0722));
        let full = colors.range() == gst_video::VideoColorRange::Range0_255;
        let (black, white, most) = if full {
            (0.0, 255.0, 255.0)
        } else {
            (16.0, 219.0, 224.0)
        };
        Self {
            red: red as f32,
            blue: blue as f32,
            black,
            white,
            most,
            name: colors.to_string(),
        }
    }

    /// From three planes, 8 bits each
    pub fn rgb(&self, planes: &[u8]) -> Vec<u8> {
        let (light, rest) = planes.split_at(planes.len() / 3);
        let (blues, reds) = rest.split_at(light.len());
        let mut rgb = Vec::with_capacity(planes.len());
        for ((light, blue), red) in light.iter().zip(blues).zip(reds) {
            let light = (f32::from(*light) - self.black) / self.white;
            let r = light + 2.0 * (1.0 - self.red) * (f32::from(*red) - 128.0) / self.most;
            let b = light + 2.0 * (1.0 - self.blue) * (f32::from(*blue) - 128.0) / self.most;
            let g = (light - self.red * r - self.blue * b) / (1.0 - self.red - self.blue);
            // `as` stops at 0 and 255.
            rgb.extend([r, g, b].map(|color| (color * 255.0).round() as u8));
        }
        rgb
    }

    /// To three planes, 10 bits each
    pub fn planes(&self, rgb: &[u8]) -> Vec<u8> {
        let size = rgb.len() / 3 * 2;
        let mut planes = vec![0; size * 3];
        let (lights, rest) = planes.split_at_mut(size);
        let (blues, reds) = rest.split_at_mut(size);
        let to = (lights.chunks_exact_mut(2).zip(blues.chunks_exact_mut(2)))
            .zip(reds.chunks_exact_mut(2));
        for (rgb, ((light, blue), red)) in rgb.chunks_exact(3).zip(to) {
            let [r, g, b] = [rgb[0], rgb[1], rgb[2]].map(|color| f32::from(color) / 255.0);
            let y = self.red * r + (1.0 - self.red - self.blue) * g + self.blue * b;
            let difference =
                |color: f32, part: f32| 128.0 + self.most * (color - y) / (2.0 * (1.0 - part));
            let ten = |value: f32| ((value * 4.0).round() as u16).min(1023).to_le_bytes();
            light.copy_from_slice(&ten(self.black + self.white * y));
            blue.copy_from_slice(&ten(difference(b, self.blue)));
            red.copy_from_slice(&ten(difference(r, self.red)));
        }
        planes
    }
}

/// 8 bits for each number of a picture that has 10
pub fn eight(ten: &[u8]) -> Vec<u8> {
    let numbers = ten.as_chunks::<2>().0.iter();
    numbers
        .map(|ten| ((u16::from_le_bytes(*ten) + 2) >> 2).min(255) as u8)
        .collect()
}

/// What the way to the AI and back takes from a picture: colors beyond red, green and blue, and two of its ten bits
pub fn lost(colors: &Colors, ten: &[u8]) -> Vec<i16> {
    let number = |ten: &[u8; 2]| u16::from_le_bytes(*ten) as i16;
    let back = colors.planes(&colors.rgb(&eight(ten)));
    let both = ten.as_chunks().0.iter().zip(back.as_chunks().0);
    both.map(|(ten, back)| number(ten) - number(back)).collect()
}

/// A picture that the AI drew, with what the two pictures it is between had lost
pub fn whole(colors: &Colors, rgb: &[u8], [one, other]: [&[i16]; 2], part: f32) -> Vec<u8> {
    let mut ten = colors.planes(rgb);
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
    use gst_video::VideoColorimetry;

    #[test]
    fn a_picture_gets_back_what_it_lost_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors: VideoColorimetry = "bt709".parse().unwrap();
        let colors = Colors::new(&colors);
        let ten = |planes: [[u16; 2]; 3]| -> Vec<u8> {
            let all = planes.as_flattened().iter();
            all.flat_map(|number| number.to_le_bytes()).collect()
        };
        // A dark red that no screen can show and an even gray, then the same two a bit brighter
        let one = ten([[133, 501], [401, 512], [803, 512]]);
        let other = ten([[141, 509], [401, 512], [803, 512]]);
        let rgb = colors.rgb(&eight(&one));
        assert_ne!(colors.planes(&rgb), one);
        let lost = [&one, &other].map(|ten| lost(&colors, ten));
        assert_eq!(whole(&colors, &rgb, [&lost[0], &lost[1]], 0.0), one);
        let rgb = colors.rgb(&eight(&other));
        assert_eq!(whole(&colors, &rgb, [&lost[0], &lost[1]], 1.0), other);
    }

    #[test]
    fn colors_stay_the_same_on_the_way_to_the_ai() {
        gst::init().unwrap();
        let colors: VideoColorimetry = "bt709".parse().unwrap();
        let colors = Colors::new(&colors);
        let rgb = [
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 120, 80, 200,
        ];
        let back = colors.rgb(&eight(&colors.planes(&rgb)));
        assert_eq!(back.len(), rgb.len());
        for (one, other) in back.iter().zip(&rgb) {
            assert!(one.abs_diff(*other) <= 2, "{back:?}");
        }
    }

    #[test]
    fn colors_are_the_same_after_going_there_and_back() {
        gst::init().unwrap();
        for name in ["bt709", "bt601", "bt2020", "1:4:0:0"] {
            let colors = Colors::new(&name.parse().unwrap());
            // Only colors that exist in all of them, others are cut off
            let lights: Vec<u8> = (80..=180).collect();
            let size = lights.len();
            for (blue, red) in [(128, 128), (110, 140), (150, 120), (128, 160), (100, 128)] {
                let planes = [lights.clone(), vec![blue; size], vec![red; size]].concat();
                let back = colors.planes(&colors.rgb(&planes));
                for (old, new) in planes.iter().zip(back.chunks_exact(2)) {
                    let new = f32::from(u16::from_le_bytes([new[0], new[1]])) / 4.0;
                    assert!(
                        (f32::from(*old) - new).abs() <= 0.75,
                        "{name}: {old} is {new}"
                    );
                }
            }
        }
        let colors = Colors::new(&"bt709".parse().unwrap());
        assert_eq!(colors.rgb(&[16, 128, 128]), [0, 0, 0]);
        assert_eq!(colors.rgb(&[235, 128, 128]), [255, 255, 255]);
        assert_eq!(colors.rgb(&[63, 102, 240]), [255, 1, 0]);
        let full = Colors::new(&"1:4:0:0".parse().unwrap());
        assert_eq!(full.rgb(&[0, 128, 128]), [0, 0, 0]);
        assert_eq!(full.rgb(&[255, 128, 128]), [255, 255, 255]);
    }
}
