//! H.264's bitstream syntax outside the macroblocks: the RBSP bit reader, sequence and picture parameter
//! sets, and slice headers (clause 7), for the streams the PSP plays: progressive, 8-bit 4:2:0, CABAC,
//! I and P slices. What lies outside that is reported as unsupported rather than decoded wrongly.

use crate::mpeg::decoder::DecoderError;

pub(super) fn invalid(what: &str) -> DecoderError {
    DecoderError::InvalidData(format!("H.264: {what}"))
}

/// An RBSP (emulation prevention bytes already removed), read most significant bit first.
pub(super) struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(super) fn position(&self) -> usize {
        self.position
    }

    pub(super) fn data(&self) -> &'a [u8] {
        self.data
    }

    pub(super) fn bit(&mut self) -> Result<u32, DecoderError> {
        let byte = *self.data.get(self.position / 8).ok_or_else(|| invalid("syntax past the end of its NAL unit"))?;
        let bit = u32::from(byte >> (7 - self.position % 8) & 1);
        self.position += 1;
        Ok(bit)
    }

    pub(super) fn flag(&mut self) -> Result<bool, DecoderError> {
        Ok(self.bit()? == 1)
    }

    pub(super) fn u(&mut self, count: u32) -> Result<u32, DecoderError> {
        let mut value = 0;
        for _ in 0..count {
            value = value << 1 | self.bit()?;
        }
        Ok(value)
    }

    /// ue(v): an Exp-Golomb code.
    pub(super) fn ue(&mut self) -> Result<u32, DecoderError> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(invalid("Exp-Golomb code too long"));
            }
        }
        Ok(((1u64 << zeros) - 1 + u64::from(self.u(zeros)?)) as u32)
    }

    /// se(v): a signed Exp-Golomb code.
    pub(super) fn se(&mut self) -> Result<i32, DecoderError> {
        let code = i64::from(self.ue()?);
        Ok(if code & 1 == 1 { (code + 1) / 2 } else { -(code / 2) } as i32)
    }

    /// Whether syntax remains before the RBSP's stop bit (7.2's more_rbsp_data).
    pub(super) fn more_data(&self) -> bool {
        let Some(last) = self.data.iter().rposition(|&byte| byte != 0) else {
            return false;
        };
        let stop = last * 8 + 7 - self.data[last].trailing_zeros() as usize;
        self.position < stop
    }
}

/// Splits an Annex B byte stream into NAL units (with their header byte), emulation prevention bytes left in.
pub(super) fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= stream.len() {
        if stream[at] == 0 && stream[at + 1] == 0 && stream[at + 2] == 1 {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut units = Vec::new();
    for (index, &start) in starts.iter().enumerate() {
        let mut end = starts.get(index + 1).map_or(stream.len(), |&next| next - 3);
        // Trailing zeros belong to the next start code (a four-byte one) or are padding.
        while end > start && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            units.push(&stream[start..end]);
        }
    }
    units
}

/// A NAL unit's payload with its emulation prevention bytes (00 00 03) removed.
pub(super) fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Sps {
    pub width_mbs: usize,
    pub height_mbs: usize,
    pub frame_num_bits: u32,
    pub poc_type: u32,
    pub poc_lsb_bits: u32,
    pub max_ref_frames: u32,
    pub direct_8x8_inference: bool,
    /// Frame cropping in luma samples: left, right, top, bottom.
    pub crop: [u32; 4],
    /// max_num_reorder_frames from the VUI's bitstream restriction, when the stream gives it.
    pub reorder: Option<u32>,
}

impl Sps {
    pub(super) fn parse(bits: &mut Bits) -> Result<(u32, Sps), DecoderError> {
        let profile = bits.u(8)?;
        bits.u(16)?; // constraint flags, reserved bits, level_idc
        let id = bits.ue()?;
        if id > 31 {
            return Err(invalid("seq_parameter_set_id"));
        }
        if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
            let chroma_format = bits.ue()?;
            if chroma_format != 1 {
                return Err(DecoderError::Unsupported("H.264 chroma other than 4:2:0"));
            }
            if bits.ue()? != 0 || bits.ue()? != 0 {
                return Err(DecoderError::Unsupported("H.264 bit depth above 8"));
            }
            bits.flag()?; // qpprime_y_zero_transform_bypass_flag
            if bits.flag()? {
                return Err(DecoderError::Unsupported("H.264 scaling matrices"));
            }
        }
        let frame_num_bits = bits.ue()? + 4;
        let poc_type = bits.ue()?;
        let mut poc_lsb_bits = 0;
        match poc_type {
            0 => poc_lsb_bits = bits.ue()? + 4,
            1 => {
                // Read past for the rest of the set; slices of type 1 are reported unsupported.
                bits.flag()?;
                bits.se()?;
                bits.se()?;
                let cycle = bits.ue()?;
                if cycle > 255 {
                    return Err(invalid("num_ref_frames_in_pic_order_cnt_cycle"));
                }
                for _ in 0..cycle {
                    bits.se()?;
                }
            }
            2 => {}
            _ => return Err(invalid("pic_order_cnt_type")),
        }
        let max_ref_frames = bits.ue()?;
        if max_ref_frames > 16 {
            return Err(invalid("max_num_ref_frames"));
        }
        bits.flag()?; // gaps_in_frame_num_value_allowed_flag
        let width_mbs = bits.ue()? as usize + 1;
        let height_mbs = bits.ue()? as usize + 1;
        if !bits.flag()? {
            return Err(DecoderError::Unsupported("H.264 field or MBAFF coding"));
        }
        let direct_8x8_inference = bits.flag()?;
        let mut crop = [0; 4];
        if bits.flag()? {
            for value in &mut crop {
                // In 4:2:0 frames a crop unit is two luma samples either way.
                *value = bits.ue()? * 2;
            }
        }
        // A VUI that cannot be read only costs its reorder depth.
        let reorder = if bits.flag()? { vui_reorder(bits).ok().flatten() } else { None };
        if width_mbs * 16 > 720 || height_mbs * 16 > 576 {
            return Err(DecoderError::Unsupported("H.264 pictures larger than 720x576"));
        }
        let sps = Sps {
            width_mbs,
            height_mbs,
            frame_num_bits,
            poc_type,
            poc_lsb_bits,
            max_ref_frames,
            direct_8x8_inference,
            crop,
            reorder,
        };
        Ok((id, sps))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Pps {
    pub sps: u32,
    pub bottom_field_pic_order: bool,
    pub ref_idx_default: [u32; 2],
    pub weighted_pred: bool,
    pub weighted_bipred: u32,
    pub init_qp: i32,
    pub chroma_qp_offset: i32,
    pub deblocking_control: bool,
    pub redundant_pic_cnt: bool,
}

impl Pps {
    pub(super) fn parse(bits: &mut Bits) -> Result<(u32, Pps), DecoderError> {
        let id = bits.ue()?;
        if id > 255 {
            return Err(invalid("pic_parameter_set_id"));
        }
        let sps = bits.ue()?;
        if !bits.flag()? {
            return Err(DecoderError::Unsupported("H.264 CAVLC"));
        }
        let bottom_field_pic_order = bits.flag()?;
        if bits.ue()? != 0 {
            return Err(DecoderError::Unsupported("H.264 slice groups"));
        }
        let ref_idx_default = [bits.ue()? + 1, bits.ue()? + 1];
        let weighted_pred = bits.flag()?;
        let weighted_bipred = bits.u(2)?;
        let init_qp = 26 + bits.se()?;
        bits.se()?; // pic_init_qs_minus26
        let chroma_qp_offset = bits.se()?;
        let deblocking_control = bits.flag()?;
        if bits.flag()? {
            return Err(DecoderError::Unsupported("H.264 constrained intra prediction"));
        }
        let redundant_pic_cnt = bits.flag()?;
        if bits.more_data() {
            if bits.flag()? {
                return Err(DecoderError::Unsupported("H.264 8x8 transform"));
            }
            if bits.flag()? {
                return Err(DecoderError::Unsupported("H.264 scaling matrices"));
            }
            if bits.se()? != chroma_qp_offset {
                return Err(DecoderError::Unsupported("H.264 separate Cr QP offset"));
            }
        }
        if !(0..=51).contains(&init_qp) || !(-12..=12).contains(&chroma_qp_offset) {
            return Err(invalid("picture parameter set QP"));
        }
        let pps = Pps {
            sps,
            bottom_field_pic_order,
            ref_idx_default,
            weighted_pred,
            weighted_bipred,
            init_qp,
            chroma_qp_offset,
            deblocking_control,
            redundant_pic_cnt,
        };
        Ok((id, pps))
    }
}

/// Explicit weights for one reference picture: luma (weight, offset) and each chroma component's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Weights {
    pub luma: (i32, i32),
    pub chroma: [(i32, i32); 2],
}

#[derive(Clone, Debug)]
pub(super) struct SliceHeader {
    pub first_mb: usize,
    pub intra: bool,
    /// A B slice.
    pub b: bool,
    pub pps: u32,
    pub frame_num: u32,
    pub idr: bool,
    pub nal_ref_idc: u8,
    pub poc_lsb: u32,
    pub delta_poc_bottom: i32,
    /// num_ref_idx_l0_active and num_ref_idx_l1_active.
    pub ref_count: [u32; 2],
    /// Each list's ref_pic_list_modification: (modification_of_pic_nums_idc 0 or 1, abs_diff_pic_num_minus1).
    pub modifications: [Vec<(u32, u32)>; 2],
    /// Adaptive reference marking: the difference_of_pic_nums_minus1 of each picture it marks unused.
    pub marking: Option<Vec<u32>>,
    /// luma_log2_weight_denom, chroma_log2_weight_denom and the weights by reference index, when the
    /// picture parameter set asks for explicit weighted prediction.
    pub weights: Option<(u32, u32, Vec<Weights>)>,
    pub cabac_init_idc: usize,
    pub qp: i32,
    pub disable_deblocking: u32,
    pub alpha_offset: i32,
    pub beta_offset: i32,
}

impl SliceHeader {
    /// Reads a slice header (after the NAL header byte); `bits` is left at the start of the slice data.
    pub(super) fn parse(
        bits: &mut Bits,
        nal_type: u8,
        nal_ref_idc: u8,
        sps_of: impl Fn(u32) -> Option<(Sps, Pps)>,
    ) -> Result<SliceHeader, DecoderError> {
        let first_mb = bits.ue()? as usize;
        let slice_type = bits.ue()? % 5;
        let (intra, b) = match slice_type {
            0 => (false, false),
            1 => (false, true),
            2 => (true, false),
            _ => return Err(DecoderError::Unsupported("H.264 SP and SI slices")),
        };
        let pps_id = bits.ue()?;
        let (sps, pps) = sps_of(pps_id).ok_or_else(|| invalid("a slice before its parameter sets"))?;
        let frame_num = bits.u(sps.frame_num_bits)?;
        let idr = nal_type == 5;
        if idr {
            bits.ue()?; // idr_pic_id
        }
        let (mut poc_lsb, mut delta_poc_bottom) = (0, 0);
        if sps.poc_type == 0 {
            poc_lsb = bits.u(sps.poc_lsb_bits)?;
            if pps.bottom_field_pic_order {
                delta_poc_bottom = bits.se()?;
            }
        }
        if sps.poc_type == 1 {
            return Err(DecoderError::Unsupported("H.264 pic_order_cnt_type 1"));
        }
        if pps.redundant_pic_cnt {
            bits.ue()?;
        }
        if b {
            if !bits.flag()? {
                return Err(DecoderError::Unsupported("H.264 temporal direct prediction"));
            }
            if pps.weighted_bipred != 0 {
                return Err(DecoderError::Unsupported("H.264 weighted bi-prediction"));
            }
        }
        let mut ref_count = [0, 0];
        let mut modifications: [Vec<(u32, u32)>; 2] = [Vec::new(), Vec::new()];
        if !intra {
            ref_count = [pps.ref_idx_default[0], if b { pps.ref_idx_default[1] } else { 0 }];
            if bits.flag()? {
                ref_count[0] = bits.ue()? + 1;
                if b {
                    ref_count[1] = bits.ue()? + 1;
                }
            }
            if ref_count[0] > 32 || ref_count[1] > 32 {
                return Err(invalid("num_ref_idx_active"));
            }
            for list in &mut modifications[..if b { 2 } else { 1 }] {
                if bits.flag()? {
                    loop {
                        match bits.ue()? {
                            3 => break,
                            idc @ 0..=1 => list.push((idc, bits.ue()?)),
                            2 => return Err(DecoderError::Unsupported("H.264 long-term references")),
                            _ => return Err(invalid("modification_of_pic_nums_idc")),
                        }
                        if list.len() > 33 {
                            return Err(invalid("reference list modification"));
                        }
                    }
                }
            }
        }
        let ref_idx_l0_active = ref_count[0];
        let mut weights = None;
        if pps.weighted_pred && !intra && !b {
            let luma_denom = bits.ue()?;
            let chroma_denom = bits.ue()?;
            if luma_denom > 7 || chroma_denom > 7 {
                return Err(invalid("weight denominator"));
            }
            let mut list = Vec::new();
            for _ in 0..ref_idx_l0_active {
                let mut entry = Weights { luma: (1 << luma_denom, 0), chroma: [(1 << chroma_denom, 0); 2] };
                if bits.flag()? {
                    entry.luma = (bits.se()?, bits.se()?);
                }
                if bits.flag()? {
                    for component in &mut entry.chroma {
                        *component = (bits.se()?, bits.se()?);
                    }
                }
                list.push(entry);
            }
            weights = Some((luma_denom, chroma_denom, list));
        }
        let mut marking = None;
        if nal_ref_idc != 0 {
            if idr {
                bits.flag()?; // no_output_of_prior_pics_flag
                if bits.flag()? {
                    return Err(DecoderError::Unsupported("H.264 long-term references"));
                }
            } else if bits.flag()? {
                // Adaptive marking: only memory_management_control_operation 1 (a short-term picture no longer
                // used for reference) without long-term pictures.
                let mut unused = Vec::new();
                loop {
                    match bits.ue()? {
                        0 => break,
                        1 => unused.push(bits.ue()?),
                        2..=6 => return Err(DecoderError::Unsupported("H.264 long-term or reset memory management")),
                        _ => return Err(invalid("memory_management_control_operation")),
                    }
                    if unused.len() > 32 {
                        return Err(invalid("memory management"));
                    }
                }
                marking = Some(unused);
            }
        }
        let cabac_init_idc = if intra { 0 } else { bits.ue()? as usize };
        if cabac_init_idc > 2 {
            return Err(invalid("cabac_init_idc"));
        }
        let qp = pps.init_qp + bits.se()?;
        if !(0..=51).contains(&qp) {
            return Err(invalid("slice QP"));
        }
        let (mut disable_deblocking, mut alpha_offset, mut beta_offset) = (0, 0, 0);
        if pps.deblocking_control {
            disable_deblocking = bits.ue()?;
            if disable_deblocking > 2 {
                return Err(invalid("disable_deblocking_filter_idc"));
            }
            if disable_deblocking != 1 {
                alpha_offset = bits.se()? * 2;
                beta_offset = bits.se()? * 2;
            }
        }
        if first_mb >= sps.width_mbs * sps.height_mbs {
            return Err(invalid("first_mb_in_slice"));
        }
        Ok(SliceHeader {
            first_mb,
            intra,
            b,
            pps: pps_id,
            frame_num,
            idr,
            nal_ref_idc,
            poc_lsb,
            delta_poc_bottom,
            ref_count,
            modifications,
            marking,
            weights,
            cabac_init_idc,
            qp,
            disable_deblocking,
            alpha_offset,
            beta_offset,
        })
    }
}

/// max_num_reorder_frames from VUI parameters (E.1.1), if they carry a bitstream restriction.
fn vui_reorder(bits: &mut Bits) -> Result<Option<u32>, DecoderError> {
    if bits.flag()? && bits.u(8)? == 255 {
        bits.u(32)?; // sar_width, sar_height
    }
    if bits.flag()? {
        bits.flag()?; // overscan_appropriate_flag
    }
    if bits.flag()? {
        bits.u(4)?; // video_format, video_full_range_flag
        if bits.flag()? {
            bits.u(24)?; // colour_primaries, transfer_characteristics, matrix_coefficients
        }
    }
    if bits.flag()? {
        bits.ue()?;
        bits.ue()?;
    }
    if bits.flag()? {
        bits.u(32)?; // num_units_in_tick
        bits.u(32)?; // time_scale
        bits.flag()?; // fixed_frame_rate_flag
    }
    let nal_hrd = bits.flag()?;
    if nal_hrd {
        hrd(bits)?;
    }
    let vcl_hrd = bits.flag()?;
    if vcl_hrd {
        hrd(bits)?;
    }
    if nal_hrd || vcl_hrd {
        bits.flag()?; // low_delay_hrd_flag
    }
    bits.flag()?; // pic_struct_present_flag
    if !bits.flag()? {
        return Ok(None);
    }
    bits.flag()?; // motion_vectors_over_pic_boundaries_flag
    for _ in 0..4 {
        bits.ue()?; // max_bytes_per_pic_denom, max_bits_per_mb_denom, log2_max_mv_length_*
    }
    Ok(Some(bits.ue()?))
}

fn hrd(bits: &mut Bits) -> Result<(), DecoderError> {
    let count = bits.ue()? + 1;
    if count > 32 {
        return Err(invalid("cpb_cnt"));
    }
    bits.u(8)?; // bit_rate_scale, cpb_size_scale
    for _ in 0..count {
        bits.ue()?;
        bits.ue()?;
        bits.flag()?;
    }
    bits.u(20)?; // four lengths
    Ok(())
}
