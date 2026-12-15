//! A variable font whose `avar` is not the identity, made from the Roboto Flex
//! asset (OFL) by swapping in a new `avar` table: weight 700, half way from the
//! default to the maximum, maps to a quarter of the way.

const ROBOTO_FLEX: &[u8] = include_bytes!("../../examples/assets/RobotoFlex-VariableFont.ttf");

/// The asset as it is. Its own `avar` maps every coordinate to itself.
pub fn roboto_flex() -> Vec<u8> {
    ROBOTO_FLEX.to_vec()
}

/// The asset with `avar` mapping wght 0.5 to 0.25 and slnt to itself.
pub fn roboto_flex_with_avar() -> Vec<u8> {
    let f2dot14 = |v: f32| ((v * 16384.0) as i16).to_be_bytes();
    let wght: &[(f32, f32)] = &[(-1.0, -1.0), (0.0, 0.0), (0.5, 0.25), (1.0, 1.0)];
    let slnt: &[(f32, f32)] = &[(-1.0, -1.0), (0.0, 0.0), (1.0, 1.0)];
    let mut avar = Vec::new();
    for field in [1u16, 0, 0, 2] {
        // majorVersion, minorVersion, reserved, axisCount: wght and slnt, in fvar order.
        avar.extend_from_slice(&field.to_be_bytes());
    }
    for map in [wght, slnt] {
        avar.extend_from_slice(&(map.len() as u16).to_be_bytes());
        for &(from, to) in map {
            avar.extend_from_slice(&f2dot14(from));
            avar.extend_from_slice(&f2dot14(to));
        }
    }
    with_table(ROBOTO_FLEX, *b"avar", avar)
}

/// `data` with table `tag` replaced by `table`.
fn with_table(data: &[u8], tag: [u8; 4], table: Vec<u8>) -> Vec<u8> {
    let u16_at = |at: usize| u16::from_be_bytes([data[at], data[at + 1]]) as usize;
    let u32_at = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = (0..u16_at(4))
        .map(|i| 12 + 16 * i)
        .map(|record| {
            let own = [data[record], data[record + 1], data[record + 2], data[record + 3]];
            let (offset, length) = (u32_at(record + 8), u32_at(record + 12));
            (own, data[offset..offset + length].to_vec())
        })
        .filter(|(own, _)| *own != tag)
        .collect();
    tables.push((tag, table));
    tables.sort_by_key(|(own, _)| *own);

    let count = tables.len() as u16;
    let selector = count.ilog2() as u16;
    let range = 16u16 << selector;
    let mut font = data[..4].to_vec();
    for field in [count, range, selector, count * 16 - range] {
        font.extend_from_slice(&field.to_be_bytes());
    }
    let mut body = Vec::new();
    let start = 12 + 16 * tables.len();
    for (own, table) in &tables {
        font.extend_from_slice(own);
        font.extend_from_slice(&[0; 4]); // checksum, which no parser here verifies
        font.extend_from_slice(&((start + body.len()) as u32).to_be_bytes());
        font.extend_from_slice(&(table.len() as u32).to_be_bytes());
        body.extend_from_slice(table);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    font.extend_from_slice(&body);
    font
}

/// The normalized coordinates a shaper reports for `variations`: through `avar` once.
pub fn shaper_coords(font: &[u8], variations: &[(&[u8; 4], f32)]) -> Vec<i16> {
    let mut face = ttf_parser::Face::parse(font, 0).unwrap();
    for &(tag, value) in variations {
        face.set_variation(ttf_parser::Tag::from_bytes(tag), value);
    }
    face.variation_coordinates().iter().map(|c| c.get()).collect()
}
