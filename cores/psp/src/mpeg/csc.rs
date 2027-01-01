//! Functional integer YUV420 -> PSP packed RGB. Matrix/range metadata is kept;
//! PSP's exact CSC coefficient/rounding equivalence is not claimed.
use super::MpegError;
use super::avc::VideoInfo;
use super::decoder::{ColorMatrix, ColorRange, VideoFrame};

pub fn validate(frame: &VideoFrame, info: VideoInfo) -> Result<(), MpegError> {
    if frame.width == 0
        || frame.height == 0
        || frame.width > 720
        || frame.height > 576
        || frame
            .crop
            .left
            .checked_add(frame.crop.right)
            .is_none_or(|n| n >= frame.width)
        || frame
            .crop
            .top
            .checked_add(frame.crop.bottom)
            .is_none_or(|n| n >= frame.height)
    {
        return Err(MpegError::Unsupported(
            "invalid backend coded/crop dimensions",
        ));
    }
    if frame.width != info.width
        || frame.height != info.height
        || frame.crop.left != info.crop_left
        || frame.crop.right != info.crop_right
        || frame.crop.top != info.crop_top
        || frame.crop.bottom != info.crop_bottom
    {
        return Err(MpegError::Unsupported(
            "decoder changed coded/crop dimensions",
        ));
    }
    for channel in 0..3 {
        let (width, height) = if channel == 0 {
            (frame.width as usize, frame.height as usize)
        } else {
            (
                frame.width.div_ceil(2) as usize,
                frame.height.div_ceil(2) as usize,
            )
        };
        let size = (height - 1)
            .checked_mul(frame.strides[channel])
            .and_then(|n| n.checked_add(width));
        if frame.strides[channel] < width
            || size.is_none_or(|size| size > frame.planes[channel].len())
        {
            return Err(MpegError::Unsupported("invalid backend YUV plane/stride"));
        }
    }
    Ok(())
}
pub fn rgb(frame: &VideoFrame, mode: u32) -> Result<Vec<u8>, MpegError> {
    validate(
        frame,
        VideoInfo {
            width: frame.width,
            height: frame.height,
            crop_left: frame.crop.left,
            crop_top: frame.crop.top,
            crop_right: frame.crop.right,
            crop_bottom: frame.crop.bottom,
        },
    )?;
    if mode > 3 {
        return Err(MpegError::Unsupported("invalid CSC pixel format"));
    }
    let width = frame.width - frame.crop.left - frame.crop.right;
    let height = frame.height - frame.crop.top - frame.crop.bottom;
    let bpp = if mode == 3 { 4 } else { 2 };
    let mut out = Vec::with_capacity(width as usize * height as usize * bpp);
    for row in frame.crop.top..frame.height - frame.crop.bottom {
        for column in frame.crop.left..frame.width - frame.crop.right {
            let y = i32::from(frame.planes[0][row as usize * frame.strides[0] + column as usize]);
            let u = i32::from(
                frame.planes[1][(row / 2) as usize * frame.strides[1] + (column / 2) as usize],
            ) - 128;
            let v = i32::from(
                frame.planes[2][(row / 2) as usize * frame.strides[2] + (column / 2) as usize],
            ) - 128;
            let (r, g, b) = if frame.range == ColorRange::Full {
                if frame.matrix == ColorMatrix::Bt709 {
                    (
                        y + ((403 * v + 128) >> 8),
                        y - ((48 * u + 120 * v + 128) >> 8),
                        y + ((475 * u + 128) >> 8),
                    )
                } else {
                    (
                        y + ((359 * v + 128) >> 8),
                        y - ((88 * u + 183 * v + 128) >> 8),
                        y + ((454 * u + 128) >> 8),
                    )
                }
            } else {
                let c = y - 16;
                if frame.matrix == ColorMatrix::Bt709 {
                    (
                        (298 * c + 459 * v + 128) >> 8,
                        (298 * c - 55 * u - 136 * v + 128) >> 8,
                        (298 * c + 541 * u + 128) >> 8,
                    )
                } else {
                    (
                        (298 * c + 409 * v + 128) >> 8,
                        (298 * c - 100 * u - 208 * v + 128) >> 8,
                        (298 * c + 516 * u + 128) >> 8,
                    )
                }
            };
            let [r, g, b] = [r, g, b].map(|value| value.clamp(0, 255) as u8);
            if mode == 3 {
                out.extend_from_slice(&[r, g, b, 0]);
            } else {
                let pixel = match mode {
                    0 => {
                        (u16::from(r) >> 3)
                            | ((u16::from(g) >> 2) << 5)
                            | ((u16::from(b) >> 3) << 11)
                    }
                    1 => {
                        (u16::from(r) >> 3)
                            | ((u16::from(g) >> 3) << 5)
                            | ((u16::from(b) >> 3) << 10)
                    }
                    _ => {
                        (u16::from(r) >> 4)
                            | ((u16::from(g) >> 4) << 4)
                            | ((u16::from(b) >> 4) << 8)
                    }
                };
                out.extend_from_slice(&pixel.to_le_bytes());
            }
        }
    }
    Ok(out)
}
