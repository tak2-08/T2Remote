//! App icon drawn in code: a flat "T2" on a rounded black square.
//! Also compiled into build.rs to produce the .exe icon.

/// Rounded rectangle in a 100 x 100 design space: left, top, right, bottom.
type Shape = ([f32; 4], f32);

const WHITE: [u8; 3] = [255, 255, 255];
const ORANGE: [u8; 3] = [255, 102, 0];
const BLACK: [u8; 3] = [0, 0, 0];

const LETTER_T: [Shape; 2] = [([16.0, 31.0, 47.0, 40.0], 3.0), ([27.0, 31.0, 36.0, 70.0], 3.0)];
const DIGIT_2: [Shape; 5] = [
    ([53.0, 31.0, 84.0, 40.0], 3.0),
    ([75.0, 31.0, 84.0, 55.0], 3.0),
    ([53.0, 46.0, 84.0, 55.0], 3.0),
    ([53.0, 46.0, 62.0, 70.0], 3.0),
    ([53.0, 61.0, 84.0, 70.0], 3.0),
];

fn inside(&([left, top, right, bottom], radius): &Shape, x: f32, y: f32) -> bool {
    let dx = x - x.clamp(left + radius, right - radius);
    let dy = y - y.clamp(top + radius, bottom - radius);
    dx * dx + dy * dy <= radius * radius
}

pub fn png(size: u32) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let tile: Shape = ([1.0, 1.0, 99.0, 99.0], 23.0);
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut red, mut green, mut blue, mut hits) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let at = |p: u32, s: u32| {
                        (p as f32 + (s as f32 + 0.5) / SAMPLES as f32) * 100.0 / size as f32
                    };
                    let (u, v) = (at(x, sx), at(y, sy));
                    if !inside(&tile, u, v) {
                        continue;
                    }
                    let color = if LETTER_T.iter().any(|s| inside(s, u, v)) {
                        WHITE
                    } else if DIGIT_2.iter().any(|s| inside(s, u, v)) {
                        ORANGE
                    } else {
                        BLACK
                    };
                    red += u32::from(color[0]);
                    green += u32::from(color[1]);
                    blue += u32::from(color[2]);
                    hits += 1;
                }
            }
            let average = |sum: u32| sum.checked_div(hits).unwrap_or(0) as u8;
            pixels.extend([
                average(red),
                average(green),
                average(blue),
                (hits * 255 / (SAMPLES * SAMPLES)) as u8,
            ]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut w| w.write_image_data(&pixels))
            .expect("encode icon");
    }
    out
}
