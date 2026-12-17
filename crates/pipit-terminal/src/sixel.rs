use crate::graphics::{MAX_SIDE, pixel_count};

type Color = [u8; 4];

pub(crate) fn decode(header: &[u8], bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let transparent = header.split(|&byte| byte == b';').nth(1) == Some(b"1");
    let background = if transparent { [0; 4] } else { [0, 0, 0, 255] };
    let (width, height) = walk(bytes, |_, _, _, _, _| {})?;
    let pixels = pixel_count(width, height)?;
    let mut image = background.repeat(pixels);
    walk(bytes, |x, y, repeat, pattern, color| {
        for row in 0..6 {
            if pattern & (1 << row) != 0 {
                let first = ((y + row) * width + x) as usize * 4;
                let end = first + repeat as usize * 4;
                for pixel in image[first..end].chunks_exact_mut(4) {
                    pixel.copy_from_slice(&color);
                }
            }
        }
    })?;
    Some((width, height, image))
}

fn walk(bytes: &[u8], mut paint: impl FnMut(u32, u32, u32, u8, Color)) -> Option<(u32, u32)> {
    let mut input = bytes.iter().copied().peekable();
    let mut palette = [[0, 0, 0, 255]; 256];
    palette[..16].copy_from_slice(&[
        [0, 0, 0, 255],
        [51, 51, 204, 255],
        [204, 33, 33, 255],
        [51, 204, 51, 255],
        [204, 51, 204, 255],
        [51, 204, 204, 255],
        [204, 204, 51, 255],
        [135, 135, 135, 255],
        [66, 66, 66, 255],
        [84, 84, 153, 255],
        [153, 66, 66, 255],
        [84, 153, 84, 255],
        [153, 84, 153, 255],
        [84, 153, 153, 255],
        [153, 153, 84, 255],
        [204, 204, 204, 255],
    ]);
    let mut color = 0;
    let (mut x, mut y, mut width, mut height) = (0u32, 0u32, 0u32, 0u32);
    let mut painted = 0u32;
    while let Some(byte) = input.next() {
        let (pattern, repeat) = match byte {
            b'$' => {
                x = 0;
                continue;
            }
            b'-' => {
                x = 0;
                y = y.checked_add(6)?;
                if y >= MAX_SIDE {
                    return None;
                }
                continue;
            }
            b'"' => {
                let [_, _, w, h] = params::<4>(&mut input);
                width = width.max(w);
                height = height.max(h);
                if width > MAX_SIDE || height > MAX_SIDE {
                    return None;
                }
                continue;
            }
            b'#' => {
                let [index, mode, a, b, c] = params::<5>(&mut input);
                color = usize::try_from(index).ok().filter(|n| *n < palette.len())?;
                if mode == 2 {
                    let scale = |value: u32| (value.min(100) * 255 / 100) as u8;
                    palette[color] = [scale(a), scale(b), scale(c), 255];
                } else if mode == 1 {
                    palette[color] = hls(a, b, c);
                }
                continue;
            }
            b'!' => {
                let repeat = number(&mut input).max(1);
                let symbol = input.next()?;
                if !(b'?'..=b'~').contains(&symbol) {
                    return None;
                }
                (symbol - b'?', repeat)
            }
            b'?'..=b'~' => (byte - b'?', 1),
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        let end_x = x.checked_add(repeat)?;
        let end_y = (y + 6).min(MAX_SIDE);
        if end_x > MAX_SIDE || y + 6 > MAX_SIDE {
            return None;
        }
        width = width.max(end_x);
        if pattern != 0 {
            height = height.max(end_y);
            // Overdraw can otherwise amplify a short encoded stream into unbounded work.
            painted = painted.checked_add(repeat * pattern.count_ones())?;
            if painted > 32 * 1024 * 1024 {
                return None;
            }
            paint(x, y, repeat, pattern, palette[color]);
        } else {
            height = height.max(end_y);
        }
        x = end_x;
    }
    Some((width, height))
}

type Bytes<'a> = std::iter::Peekable<std::iter::Copied<std::slice::Iter<'a, u8>>>;

fn number(input: &mut Bytes<'_>) -> u32 {
    let mut value = 0u32;
    while let Some(digit) = input.next_if(u8::is_ascii_digit) {
        value = value
            .saturating_mul(10)
            .saturating_add(u32::from(digit - b'0'));
    }
    value
}

fn params<const N: usize>(input: &mut Bytes<'_>) -> [u32; N] {
    let mut values = [0; N];
    for (index, value) in values.iter_mut().enumerate() {
        if index > 0 && input.next_if_eq(&b';').is_none() {
            break;
        }
        *value = number(input);
    }
    values
}

fn hls(h: u32, l: u32, s: u32) -> Color {
    let hue = f64::from((h % 360 + 240) % 360) / 60.0;
    let light = f64::from(l.min(100)) / 100.0;
    let chroma = (1.0 - (2.0 * light - 1.0).abs()) * f64::from(s.min(100)) / 100.0;
    let intermediate = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u8 {
        0 => (chroma, intermediate, 0.0),
        1 => (intermediate, chroma, 0.0),
        2 => (0.0, chroma, intermediate),
        3 => (0.0, intermediate, chroma),
        4 => (intermediate, 0.0, chroma),
        _ => (chroma, 0.0, intermediate),
    };
    let lift = light - chroma / 2.0;
    let scale = |value: f64| ((value + lift) * 255.0f64).round() as u8;
    [scale(r), scale(g), scale(b), 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_background_and_palette_are_bounded() {
        let (width, height, pixels) = decode(b"0;1", b"#1;2;100;0;0!3@").unwrap();
        assert_eq!((width, height), (3, 6));
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[12..16], &[0; 4]);
        assert!(decode(b"", b"!99999999999999~").is_none());
        assert!(decode(b"", b"\"1;1;4000;4000~").is_none());
    }
}
