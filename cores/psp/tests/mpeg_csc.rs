use psp::mpeg::csc;
use psp::mpeg::decoder::{ColorMatrix, ColorRange, Crop, VideoFrame};
fn frame() -> VideoFrame {
    VideoFrame {
        width: 2,
        height: 2,
        planes: [vec![81; 4], vec![90], vec![240]],
        strides: [2, 1, 1],
        crop: Crop::default(),
        matrix: ColorMatrix::Bt601,
        range: ColorRange::Limited,
        pts: None,
    }
}
#[test]
fn known_limited_bt601_red_and_all_four_psp_packed_formats() {
    let f = frame();
    for (mode, pixel) in [
        (0, vec![0x1f, 0]),
        (1, vec![0x1f, 0]),
        (2, vec![0x0f, 0]),
        (3, vec![255, 0, 0, 0]),
    ] {
        assert_eq!(csc::rgb(&f, mode).unwrap(), pixel.repeat(4));
    }
}
#[test]
fn full_range_and_bt709_metadata_change_actual_rgb_and_cropping_skips_padding() {
    let mut f = frame();
    f.width = 4;
    f.height = 4;
    f.crop = Crop {
        left: 2,
        top: 2,
        right: 0,
        bottom: 0,
    };
    f.strides = [6, 4, 4];
    f.planes = [vec![128; 24], vec![32; 8], vec![224; 8]];
    f.range = ColorRange::Full;
    let full = csc::rgb(&f, 3).unwrap();
    assert_eq!(full, [255, 92, 0, 0].repeat(4));
    f.matrix = ColorMatrix::Bt709;
    let bt709 = csc::rgb(&f, 3).unwrap();
    assert_ne!(full, bt709);
    assert_eq!(bt709, [255, 101, 0, 0].repeat(4));
}
#[test]
fn malformed_decoder_dimensions_crop_stride_plane_and_mode_are_explicit_errors() {
    for variant in 0..6 {
        let mut f = frame();
        match variant {
            0 => f.width = 0,
            1 => f.crop.left = 2,
            2 => f.strides[0] = 1,
            3 => f.planes[1].clear(),
            4 => f.crop.right = u32::MAX,
            _ => f.height = 577,
        }
        assert!(csc::rgb(&f, 3).is_err());
    }
    assert!(csc::rgb(&frame(), 4).is_err());
}
