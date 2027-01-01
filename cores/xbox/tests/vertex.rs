use xbox::vertex::{Error, Format, Kind};

fn word(kind: u32, size: u32, stride: u32) -> u32 {
    kind | size << 4 | stride << 8
}

fn format(kind: u32, size: u32) -> Format {
    Format::from_word(word(kind, size, 20)).unwrap().unwrap()
}

#[test]
fn a_word_names_the_type_the_size_and_the_stride_and_zero_size_is_off() {
    let f = Format::from_word(word(2, 3, 28)).unwrap().unwrap();
    assert_eq!((f.kind, f.size, f.stride), (Kind::F, 3, 28));
    assert_eq!(f.bytes(), 12);
    assert_eq!(Format::from_word(word(2, 0, 28)), Ok(None));
    assert_eq!(Format::from_word(0), Ok(None));
    assert_eq!(Format::from_word(word(3, 2, 8)), Err(Error::UnknownType(3)));
    assert_eq!(Format::from_word(word(7, 2, 8)), Err(Error::UnknownType(7)));
    // The color type has four components, the compressed one a single packed element.
    assert_eq!(
        Format::from_word(word(0, 3, 4)),
        Err(Error::Size { kind: Kind::UbD3d, size: 3 })
    );
    assert_eq!(
        Format::from_word(word(6, 2, 4)),
        Err(Error::Size { kind: Kind::Cmp, size: 2 })
    );
    assert_eq!(format(6, 1).bytes(), 4);
    assert_eq!(format(0, 4).bytes(), 4);
    assert_eq!(format(1, 2).bytes(), 4);
    assert_eq!(format(4, 3).bytes(), 3);
}

#[test]
fn floats_fill_the_missing_components_with_zero_and_one() {
    let bytes: Vec<u8> = [1.5f32, -2.0, 7.0, 9.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(format(2, 4).decode(&bytes), [1.5, -2.0, 7.0, 9.0]);
    assert_eq!(format(2, 3).decode(&bytes), [1.5, -2.0, 7.0, 1.0]);
    assert_eq!(format(2, 2).decode(&bytes), [1.5, -2.0, 0.0, 1.0]);
    assert_eq!(format(2, 1).decode(&bytes), [1.5, 0.0, 0.0, 1.0]);
}

#[test]
fn direct3d_colors_come_in_blue_green_red_alpha_order() {
    // 0x80ff4020 as a little-endian D3DCOLOR: bytes 20 40 ff 80.
    let color = 0x80ff_4020u32.to_le_bytes();
    let v = format(0, 4).decode(&color);
    assert_eq!(v, [255.0 / 255.0, 64.0 / 255.0, 32.0 / 255.0, 128.0 / 255.0]);
    // The OpenGL order keeps the memory order and fills from the left.
    let v = format(4, 4).decode(&color);
    assert_eq!(v, [32.0 / 255.0, 64.0 / 255.0, 255.0 / 255.0, 128.0 / 255.0]);
    let v = format(4, 2).decode(&color);
    assert_eq!(v, [32.0 / 255.0, 64.0 / 255.0, 0.0, 1.0]);
}

#[test]
fn shorts_are_normalised_or_kept_whole() {
    let bytes: Vec<u8> = [32767i16, -32768, 100, -1].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(format(1, 4).decode(&bytes), [1.0, -1.0, 100.0 / 32767.0, -1.0 / 32767.0]);
    assert_eq!(format(5, 4).decode(&bytes), [32767.0, -32768.0, 100.0, -1.0]);
    assert_eq!(format(5, 2).decode(&bytes), [32767.0, -32768.0, 0.0, 1.0]);
}

#[test]
fn compressed_normals_are_eleven_eleven_and_ten_bits_signed() {
    let pack = |x: i32, y: i32, z: i32| {
        ((x as u32) & 0x7ff) | ((y as u32) & 0x7ff) << 11 | ((z as u32) & 0x3ff) << 22
    };
    let f = format(6, 1);
    assert_eq!(f.decode(&pack(1023, 0, 0).to_le_bytes()), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(f.decode(&pack(0, -1023, 0).to_le_bytes()), [0.0, -1.0, 0.0, 1.0]);
    assert_eq!(f.decode(&pack(0, 0, 511).to_le_bytes()), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(f.decode(&pack(-1, 512, -511).to_le_bytes()), [-1.0 / 1023.0, 512.0 / 1023.0, -1.0, 1.0]);
}
