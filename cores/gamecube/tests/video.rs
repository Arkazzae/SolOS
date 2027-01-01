use gamecube::GameCube;

#[test]
fn vi_scanout_decodes_yuyv_with_stride_instead_of_exposing_the_efb() {
    let mut gc = GameCube::new();
    let memory = gc.memory_mut();
    memory.write_u16(0xcc00_2000, 1 << 4).unwrap(); // One active row.
    memory.write_u32(0xcc00_201c, 0x4000).unwrap();
    memory.write_u16(0xcc00_2048, 0x0101).unwrap(); // 16px,32bytes stride.
    let mut row = [0; 32];
    for pair in row.chunks_exact_mut(4) {
        pair.copy_from_slice(&[16, 128, 235, 128]);
    }
    memory.write_bytes(0x4000, &row).unwrap();
    let frame = gc.frame_rgb().unwrap().unwrap();
    assert_eq!((frame.width, frame.height), (16, 1));
    assert_eq!(frame.pixels, [0, 0xffffff].repeat(8));
}

#[test]
fn scanout_reports_invalid_memory_and_disabled_or_unconfigured_display() {
    let mut gc = GameCube::new();
    let mut previous = vec![0x1234; 4];
    assert!(gc.frame_rgb().unwrap().is_none());
    assert_eq!(gc.frame_rgb565(&mut previous).unwrap(), None);
    assert_eq!(previous, [0x1234; 4]);
    gc.memory_mut().write_u16(0xcc00_2048, 0x0101).unwrap();
    gc.memory_mut().write_u32(0xcc00_201c, 0x100f_ffff).unwrap();
    assert!(gc.frame_rgb().is_err());
    assert!(gc.frame_rgb565(&mut previous).is_err());
    assert_eq!(previous, [0x1234; 4]);
    gc.memory_mut().write_u16(0xcc00_2002, 0).unwrap();
    assert!(gc.frame_rgb().unwrap().is_none());
    assert_eq!(gc.frame_rgb565(&mut previous).unwrap(), None);
    assert_eq!(previous, [0x1234; 4]);
}

#[test]
fn rgb565_reuses_the_host_picture_and_matches_both_interlaced_fields() {
    let mut gc = GameCube::new();
    let memory = gc.memory_mut();
    memory.write_u16(0xcc00_2002, 1).unwrap(); // Enabled, interlaced.
    memory.write_u16(0xcc00_2000, 2 << 4).unwrap(); // Two rows per field.
    memory.write_u32(0xcc00_201c, 0x4000).unwrap();
    memory.write_u32(0xcc00_2024, 0x4040).unwrap();
    memory.write_u16(0xcc00_2048, 0x0104).unwrap(); // 16 pixels plus padding per line.
    let pairs = [
        [81, 90, 145, 240],
        [145, 54, 41, 34],
        [41, 240, 235, 110],
        [0, 255, 255, 0],
    ];
    for (i, pair) in pairs.iter().enumerate() {
        memory.write_bytes(0x4000 + 64 * i as u32, &pair.repeat(8)).unwrap();
    }

    let frame = gc.frame_rgb().unwrap().unwrap();
    let expected = [
        [0xff0000u32, 0xff4a4a],
        [0x00ff01, 0x008600],
        [0x0000ff, 0xe2e2ff],
        [0x0024ed, 0x4affff],
    ];
    assert_eq!(
        frame.pixels,
        expected.iter().flat_map(|pair| pair.repeat(8)).collect::<Vec<_>>()
    );
    let mut picture = vec![0; 128];
    let buffer = picture.as_ptr();
    assert_eq!(gc.frame_rgb565(&mut picture).unwrap(), Some((16, 4)));
    assert_eq!(picture.as_ptr(), buffer);
    let packed = frame
        .pixels
        .iter()
        .map(|p| ((p >> 19 & 31) << 11 | (p >> 10 & 63) << 5 | (p >> 3 & 31)) as u16);
    assert!(picture.iter().copied().eq(packed));

    gc.memory_mut().write_u16(0xcc00_2002, 5).unwrap(); // Top field alone.
    gc.memory_mut().write_bytes(0x4000, &[16, 128, 235, 128]).unwrap();
    assert_eq!(gc.frame_rgb565(&mut picture).unwrap(), Some((16, 2)));
    assert_eq!(picture.len(), 32);
    assert_eq!(&picture[..2], &[0, 0xffff]);
    assert_eq!(picture.as_ptr(), buffer);
}
