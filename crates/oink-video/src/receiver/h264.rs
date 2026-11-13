//! H.264 as the receiver needs it: RTP payloads to an Annex-B access unit, and
//! the sequence parameter set's picture size and output-delay declaration.

use std::ops::Range;

const START_CODE: [u8; 4] = [0, 0, 0, 1];
const NAL_SLICE_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_STAP_A: u8 = 24;
const NAL_FU_A: u8 = 28;

/// One access unit in Annex-B form, with each NAL unit's position (its header
/// byte first, start code excluded).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AccessUnit {
    pub data: Vec<u8>,
    pub nals: Vec<Range<usize>>,
}

impl AccessUnit {
    fn nal_types(&self) -> impl Iterator<Item = u8> + '_ {
        self.nals.iter().map(|range| self.data[range.start] & 0x1f)
    }

    /// Parameter sets and an IDR slice: a decoder can start here.
    pub fn is_keyframe(&self) -> bool {
        let mut seen = (false, false, false);
        for kind in self.nal_types() {
            match kind {
                NAL_SPS => seen.0 = true,
                NAL_PPS => seen.1 = true,
                NAL_SLICE_IDR => seen.2 = true,
                _ => {}
            }
        }
        seen == (true, true, true)
    }

    /// The sequence parameter set, if this access unit carries one.
    pub fn sps(&self) -> Option<&[u8]> {
        self.nals
            .iter()
            .map(|range| &self.data[range.clone()])
            .find(|nal| nal[0] & 0x1f == NAL_SPS)
    }

    /// Replaces the sequence parameter set, keeping every other NAL unit.
    pub fn replace_sps(&mut self, sps: &[u8]) {
        let mut rebuilt = AccessUnit {
            data: Vec::with_capacity(self.data.len() + sps.len()),
            nals: Vec::with_capacity(self.nals.len()),
        };
        for range in &self.nals {
            let nal = &self.data[range.clone()];
            rebuilt.push_nal(if nal[0] & 0x1f == NAL_SPS { sps } else { nal });
        }
        *self = rebuilt;
    }

    fn push_nal(&mut self, nal: &[u8]) {
        self.data.extend_from_slice(&START_CODE);
        let start = self.data.len();
        self.data.extend_from_slice(nal);
        self.nals.push(start..self.data.len());
    }
}

/// Whether an RTP payload opens a keyframe as RFC 6184 senders pack one: the
/// sequence parameter set alone, or first in a STAP-A aggregate.
pub(crate) fn opens_keyframe(payload: &[u8]) -> bool {
    match payload.first().map(|header| header & 0x1f) {
        Some(NAL_SPS) => true,
        Some(NAL_STAP_A) => payload.get(3).is_some_and(|header| header & 0x1f == NAL_SPS),
        _ => false,
    }
}

/// Rebuilds one access unit from its RTP payloads in sequence order
/// (RFC 6184 packetization mode 1: single NAL units, STAP-A and FU-A).
pub(crate) fn depacketize<'a>(payloads: impl Iterator<Item = &'a [u8]>) -> Result<AccessUnit, &'static str> {
    let mut unit = AccessUnit::default();
    let mut fragment: Option<usize> = None;
    for payload in payloads {
        let Some(&header) = payload.first() else {
            return Err("empty RTP payload");
        };
        match header & 0x1f {
            NAL_FU_A => {
                let Some(&fragment_header) = payload.get(1) else {
                    return Err("short FU-A payload");
                };
                let (start, end) = (fragment_header & 0x80 != 0, fragment_header & 0x40 != 0);
                if start {
                    if fragment.is_some() {
                        return Err("FU-A fragment restarted");
                    }
                    unit.data.extend_from_slice(&START_CODE);
                    fragment = Some(unit.data.len());
                    unit.data.push((header & 0xe0) | (fragment_header & 0x1f));
                }
                let Some(opened) = fragment else {
                    return Err("FU-A fragment without its start");
                };
                unit.data.extend_from_slice(&payload[2..]);
                if end {
                    unit.nals.push(opened..unit.data.len());
                    fragment = None;
                }
            }
            _ if fragment.is_some() => return Err("FU-A fragment was not finished"),
            NAL_STAP_A => {
                let mut rest = &payload[1..];
                while !rest.is_empty() {
                    if rest.len() < 2 {
                        return Err("short STAP-A payload");
                    }
                    let length = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                    if length == 0 || rest.len() < 2 + length {
                        return Err("invalid STAP-A unit length");
                    }
                    unit.push_nal(&rest[2..2 + length]);
                    rest = &rest[2 + length..];
                }
            }
            1..=23 => unit.push_nal(payload),
            _ => return Err("unsupported RTP H.264 payload"),
        }
    }
    if fragment.is_some() {
        return Err("FU-A fragment was not finished");
    }
    if unit.nals.is_empty() {
        return Err("access unit without NAL units");
    }
    Ok(unit)
}

/// What a sequence parameter set says about the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sps {
    pub profile_idc: u8,
    pub level_idc: u8,
    /// Cropped picture size in pixels.
    pub width: u32,
    pub height: u32,
    pub max_num_ref_frames: u32,
    /// `max_num_reorder_frames` and `max_dec_frame_buffering`, when declared.
    pub output_delay: Option<(u32, u32)>,
}

impl Sps {
    /// Decoding order is output order and nothing is held beyond the references,
    /// so a decoder may output every picture as soon as it is decoded.
    fn immediate_output(&self) -> bool {
        self.output_delay
            .is_some_and(|(reorder, buffering)| reorder == 0 && buffering <= self.max_num_ref_frames.max(1))
    }
}

/// Parses a sequence parameter set NAL unit (header byte included). The second
/// value is a copy that declares immediate output, when a baseline-profile
/// original does not: without that declaration a decoder may hold decoded
/// pictures back for reordering, which baseline streams cannot use. Other
/// profiles are never rewritten. `None` if the unit cannot be parsed.
pub(crate) fn inspect_sps(nal: &[u8]) -> Option<(Sps, Option<Vec<u8>>)> {
    if nal.first()? & 0x1f != NAL_SPS {
        return None;
    }
    let rbsp = unescape(&nal[1..]);
    let mut reader = BitReader::new(&rbsp);
    let profile_idc = reader.bits(8)? as u8;
    reader.bits(8)?; // constraint_set flags and reserved bits
    let level_idc = reader.bits(8)? as u8;
    reader.ue()?; // seq_parameter_set_id
    let mut chroma_format_idc = 1;
    let mut separate_colour_plane = false;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = reader.ue()?;
        if chroma_format_idc > 3 {
            return None;
        }
        if chroma_format_idc == 3 {
            separate_colour_plane = reader.bit()?;
        }
        reader.ue()?; // bit_depth_luma_minus8
        reader.ue()?; // bit_depth_chroma_minus8
        reader.bit()?; // qpprime_y_zero_transform_bypass_flag
        if reader.bit()? {
            // seq_scaling_matrix_present_flag
            for index in 0..if chroma_format_idc == 3 { 12 } else { 8 } {
                if reader.bit()? {
                    skip_scaling_list(&mut reader, if index < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    reader.ue()?; // log2_max_frame_num_minus4
    match reader.ue()? {
        0 => {
            reader.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            reader.bit()?; // delta_pic_order_always_zero_flag
            reader.se()?; // offset_for_non_ref_pic
            reader.se()?; // offset_for_top_to_bottom_field
            let cycle = reader.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                reader.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    let max_num_ref_frames = reader.ue()?;
    reader.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width_in_mbs = reader.ue()?.checked_add(1)?;
    let height_in_map_units = reader.ue()?.checked_add(1)?;
    let frame_mbs_only = reader.bit()?;
    if !frame_mbs_only {
        reader.bit()?; // mb_adaptive_frame_field_flag
    }
    reader.bit()?; // direct_8x8_inference_flag
    let mut crop = (0, 0, 0, 0);
    if reader.bit()? {
        crop = (reader.ue()?, reader.ue()?, reader.ue()?, reader.ue()?);
    }
    let chroma_array_type = if separate_colour_plane { 0 } else { chroma_format_idc };
    let frame_height_factor = if frame_mbs_only { 1 } else { 2 };
    let (crop_unit_x, crop_unit_y) = match chroma_array_type {
        0 | 3 => (1, frame_height_factor),
        1 => (2, 2 * frame_height_factor),
        _ => (2, frame_height_factor),
    };
    let width = width_in_mbs
        .checked_mul(16)?
        .checked_sub(crop_unit_x * crop.0.checked_add(crop.1)?)?;
    let height = height_in_map_units
        .checked_mul(16 * frame_height_factor)?
        .checked_sub(crop_unit_y * crop.2.checked_add(crop.3)?)?;
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return None;
    }

    // Everything before `vui_parameters_present_flag` is kept bit for bit.
    let mut writer = BitWriter::default();
    writer.copy(&rbsp, reader.position());
    let restriction = Restriction {
        motion_vectors_over_pic_boundaries: true,
        max_bytes_per_pic_denom: 2,
        max_bits_per_mb_denom: 1,
        log2_max_mv_length_horizontal: 16,
        log2_max_mv_length_vertical: 16,
        max_num_reorder_frames: 0,
        max_dec_frame_buffering: max_num_ref_frames,
    };
    writer.bit(true); // vui_parameters_present_flag
    let output_delay = if reader.bit()? {
        copy_vui(&mut reader, &mut writer, restriction)?
    } else {
        // aspect ratio, overscan, video signal, chroma location, timing, NAL HRD,
        // VCL HRD and picture structure are all absent.
        writer.bits(0, 8);
        restriction.write(&mut writer);
        None
    };
    let sps = Sps {
        profile_idc,
        level_idc,
        width,
        height,
        max_num_ref_frames,
        output_delay,
    };
    // Only baseline rules out reordered (B) pictures by itself.
    if sps.immediate_output() || profile_idc != 66 {
        return Some((sps, None));
    }
    let mut rewritten = vec![nal[0]];
    rewritten.extend(escape(&writer.finish()));
    Some((sps, Some(rewritten)))
}

/// `bitstream_restriction` fields of the video usability information.
#[derive(Clone, Copy)]
struct Restriction {
    motion_vectors_over_pic_boundaries: bool,
    max_bytes_per_pic_denom: u32,
    max_bits_per_mb_denom: u32,
    log2_max_mv_length_horizontal: u32,
    log2_max_mv_length_vertical: u32,
    max_num_reorder_frames: u32,
    max_dec_frame_buffering: u32,
}

impl Restriction {
    fn write(self, writer: &mut BitWriter) {
        writer.bit(true); // bitstream_restriction_flag
        writer.bit(self.motion_vectors_over_pic_boundaries);
        writer.ue(self.max_bytes_per_pic_denom);
        writer.ue(self.max_bits_per_mb_denom);
        writer.ue(self.log2_max_mv_length_horizontal);
        writer.ue(self.log2_max_mv_length_vertical);
        writer.ue(self.max_num_reorder_frames);
        writer.ue(self.max_dec_frame_buffering);
    }
}

/// Copies the usability information up to its bitstream restriction, which is
/// written from `immediate` (keeping the stream's own motion-vector limits).
/// Returns the output delay the original declared.
fn copy_vui(reader: &mut BitReader<'_>, writer: &mut BitWriter, immediate: Restriction) -> Option<Option<(u32, u32)>> {
    if copy_bit(reader, writer)? {
        // aspect_ratio_info_present_flag
        if copy_bits(reader, writer, 8)? == 255 {
            copy_bits(reader, writer, 32)?; // sar_width, sar_height
        }
    }
    if copy_bit(reader, writer)? {
        copy_bit(reader, writer)?; // overscan_appropriate_flag
    }
    if copy_bit(reader, writer)? {
        // video_signal_type_present_flag
        copy_bits(reader, writer, 4)?; // video_format, video_full_range_flag
        if copy_bit(reader, writer)? {
            copy_bits(reader, writer, 24)?; // colour primaries, transfer and matrix
        }
    }
    if copy_bit(reader, writer)? {
        // chroma_loc_info_present_flag
        copy_ue(reader, writer)?;
        copy_ue(reader, writer)?;
    }
    if copy_bit(reader, writer)? {
        // timing_info_present_flag
        copy_bits(reader, writer, 32)?; // num_units_in_tick
        copy_bits(reader, writer, 32)?; // time_scale
        copy_bit(reader, writer)?; // fixed_frame_rate_flag
    }
    let nal_hrd = copy_bit(reader, writer)?;
    if nal_hrd {
        copy_hrd(reader, writer)?;
    }
    let vcl_hrd = copy_bit(reader, writer)?;
    if vcl_hrd {
        copy_hrd(reader, writer)?;
    }
    if nal_hrd || vcl_hrd {
        copy_bit(reader, writer)?; // low_delay_hrd_flag
    }
    copy_bit(reader, writer)?; // pic_struct_present_flag
    let mut restriction = immediate;
    let mut declared = None;
    if reader.bit()? {
        restriction.motion_vectors_over_pic_boundaries = reader.bit()?;
        restriction.max_bytes_per_pic_denom = reader.ue()?;
        restriction.max_bits_per_mb_denom = reader.ue()?;
        restriction.log2_max_mv_length_horizontal = reader.ue()?;
        restriction.log2_max_mv_length_vertical = reader.ue()?;
        declared = Some((reader.ue()?, reader.ue()?));
    }
    restriction.write(writer);
    Some(declared)
}

fn copy_hrd(reader: &mut BitReader<'_>, writer: &mut BitWriter) -> Option<()> {
    let count = copy_ue(reader, writer)?.checked_add(1)?;
    if count > 32 {
        return None;
    }
    copy_bits(reader, writer, 8)?; // bit_rate_scale, cpb_size_scale
    for _ in 0..count {
        copy_ue(reader, writer)?; // bit_rate_value_minus1
        copy_ue(reader, writer)?; // cpb_size_value_minus1
        copy_bit(reader, writer)?; // cbr_flag
    }
    copy_bits(reader, writer, 20)?; // four five-bit lengths
    Some(())
}

fn copy_bit(reader: &mut BitReader<'_>, writer: &mut BitWriter) -> Option<bool> {
    let bit = reader.bit()?;
    writer.bit(bit);
    Some(bit)
}

fn copy_bits(reader: &mut BitReader<'_>, writer: &mut BitWriter, count: u32) -> Option<u32> {
    let value = reader.bits(count)?;
    writer.bits(value, count);
    Some(value)
}

fn copy_ue(reader: &mut BitReader<'_>, writer: &mut BitWriter) -> Option<u32> {
    let value = reader.ue()?;
    writer.ue(value);
    Some(value)
}

fn skip_scaling_list(reader: &mut BitReader<'_>, size: usize) -> Option<()> {
    let (mut last, mut next) = (8_i32, 8_i32);
    for _ in 0..size {
        if next != 0 {
            next = (last + reader.se()? + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Removes emulation prevention bytes (`00 00 03` carries `00 00`).
fn unescape(data: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &byte in data {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        result.push(byte);
    }
    result
}

/// Inserts emulation prevention bytes so no start code appears in the payload.
fn escape(data: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(data.len() + 4);
    let mut zeros = 0;
    for &byte in data {
        if zeros >= 2 && byte <= 3 {
            result.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        result.push(byte);
    }
    result
}

struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// Bits consumed so far.
    fn position(&self) -> usize {
        self.position
    }

    fn bit(&mut self) -> Option<bool> {
        let byte = *self.data.get(self.position / 8)?;
        let bit = byte >> (7 - self.position % 8) & 1 == 1;
        self.position += 1;
        Some(bit)
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        debug_assert!(count <= 32);
        let mut value = 0_u32;
        for _ in 0..count {
            value = value << 1 | u32::from(self.bit()?);
        }
        Some(value)
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1_u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }

    /// Signed Exp-Golomb.
    fn se(&mut self) -> Option<i32> {
        let value = self.ue()?;
        let magnitude = value.div_ceil(2) as i32;
        Some(if value % 2 == 1 { magnitude } else { -magnitude })
    }
}

#[derive(Default)]
struct BitWriter {
    data: Vec<u8>,
    /// Bits used in the last byte, 0 when it is full or there is none.
    used: u32,
}

impl BitWriter {
    fn bit(&mut self, bit: bool) {
        if self.used == 0 {
            self.data.push(0);
        }
        if bit {
            *self.data.last_mut().expect("a byte was just ensured") |= 1 << (7 - self.used);
        }
        self.used = (self.used + 1) % 8;
    }

    fn bits(&mut self, value: u32, count: u32) {
        for shift in (0..count).rev() {
            self.bit(value >> shift & 1 == 1);
        }
    }

    fn ue(&mut self, value: u32) {
        let coded = u64::from(value) + 1;
        let length = 64 - coded.leading_zeros();
        self.bits(0, length - 1);
        for shift in (0..length).rev() {
            self.bit(coded >> shift & 1 == 1);
        }
    }

    /// Copies the first `count` bits of `source`.
    fn copy(&mut self, source: &[u8], count: usize) {
        for index in 0..count {
            self.bit(source[index / 8] >> (7 - index % 8) & 1 == 1);
        }
    }

    /// Appends the RBSP trailing bits and returns the bytes.
    fn finish(mut self) -> Vec<u8> {
        self.bit(true);
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
        digits
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    /// The Mac's hardware encoder at 1600×900 (constrained baseline, level 4.2):
    /// no usability information at all.
    const VIDEOTOOLBOX_1600X900: &str = "2742c02a ab403203 9fce80";
    /// x264 baseline at 1280×720 with timing and CBR HRD parameters; it declares
    /// no reordering and a decoded-picture buffer of exactly its references.
    const X264_BASELINE_HRD_720P: &str =
        "6742c01f d9005005 bb011000 00030010 00000303 c626000f 424001e8 4e493007 8c1924";
    /// x264 high profile at 1918×1078 (cropped from 1920×1088) with two B-frames.
    const X264_HIGH_1918X1078: &str = "67640028 acd94078 0227a9b0 11000003 00010000 03003c0f 183196";

    #[test]
    fn the_mac_encoders_sps_gains_an_immediate_output_declaration_and_keeps_its_picture() {
        let original = hex(VIDEOTOOLBOX_1600X900);
        let (sps, rewritten) = inspect_sps(&original).unwrap();
        assert_eq!((sps.width, sps.height), (1600, 900));
        assert_eq!((sps.profile_idc, sps.level_idc, sps.max_num_ref_frames), (66, 42, 1));
        assert_eq!(sps.output_delay, None);
        let rewritten = rewritten.expect("an undeclared output delay is rewritten");
        let (again, unchanged) = inspect_sps(&rewritten).unwrap();
        assert_eq!(
            again,
            Sps {
                output_delay: Some((0, 1)),
                ..sps
            }
        );
        assert_eq!(
            unchanged, None,
            "a stream that already outputs immediately is left alone"
        );
        // The fixed-length head (profile, constraints, level) is untouched.
        assert_eq!(rewritten[..4], original[..4]);
    }

    /// `oink-present`'s probe substitutes exactly these bytes to decode what a
    /// session delivers; it cannot call this crate. Keep the two in step.
    #[test]
    fn the_shared_fixtures_parameter_set_is_rewritten_to_the_probes_bytes() {
        let fixture = include_bytes!("../../tests/fixtures/extended-display-640x360.h264");
        let original = hex("2742c01fab405017fca8");
        assert!(fixture.windows(original.len()).any(|window| window == original));
        let (sps, rewritten) = inspect_sps(&original).unwrap();
        assert_eq!((sps.width, sps.height), (640, 360));
        assert_eq!(rewritten, Some(hex("2742c01fab405017fcb00da08846a0")));
    }

    #[test]
    fn a_stream_that_already_outputs_immediately_is_left_alone() {
        let (sps, rewritten) = inspect_sps(&hex(X264_BASELINE_HRD_720P)).unwrap();
        assert_eq!(
            (sps.width, sps.height, sps.profile_idc, sps.level_idc),
            (1280, 720, 66, 31)
        );
        assert_eq!(sps.output_delay, Some((0, sps.max_num_ref_frames)));
        assert_eq!(rewritten, None);
    }

    /// A baseline SPS for 640×360 whose usability information uses every
    /// optional part. `restriction` is the motion-vector flag, the four limits,
    /// then `max_num_reorder_frames` and `max_dec_frame_buffering`.
    fn sps_with_full_vui(restriction: Option<(bool, [u32; 6])>) -> Vec<u8> {
        let mut writer = BitWriter::default();
        writer.bits(66, 8); // profile_idc
        writer.bits(0xc0, 8); // constraint flags
        writer.bits(30, 8); // level_idc
        writer.ue(0); // seq_parameter_set_id
        writer.ue(0); // log2_max_frame_num_minus4
        writer.ue(2); // pic_order_cnt_type
        writer.ue(2); // max_num_ref_frames
        writer.bit(false); // gaps_in_frame_num_value_allowed_flag
        writer.ue(39); // pic_width_in_mbs_minus1: 640
        writer.ue(22); // pic_height_in_map_units_minus1: 368
        writer.bit(true); // frame_mbs_only_flag
        writer.bit(true); // direct_8x8_inference_flag
        writer.bit(true); // frame_cropping_flag
        for offset in [0, 0, 0, 4] {
            writer.ue(offset); // bottom: 4 × 2 = 8 rows
        }
        writer.bit(true); // vui_parameters_present_flag
        writer.bit(true); // aspect_ratio_info_present_flag
        writer.bits(255, 8); // Extended_SAR
        writer.bits(4, 16);
        writer.bits(3, 16);
        writer.bit(true); // overscan_info_present_flag
        writer.bit(false);
        writer.bit(true); // video_signal_type_present_flag
        writer.bits(5, 3);
        writer.bit(false);
        writer.bit(true); // colour_description_present_flag
        writer.bits(0x01_01_01, 24);
        writer.bit(true); // chroma_loc_info_present_flag
        writer.ue(1);
        writer.ue(1);
        writer.bit(true); // timing_info_present_flag
        writer.bits(1001, 32);
        writer.bits(120_000, 32);
        writer.bit(true);
        for _ in 0..2 {
            writer.bit(true); // nal_ then vcl_hrd_parameters_present_flag
            writer.ue(1); // cpb_cnt_minus1
            writer.bits(0x12, 8);
            for _ in 0..2 {
                writer.ue(1000);
                writer.ue(2000);
                writer.bit(true);
            }
            writer.bits(0x5_4321 & 0xf_ffff, 20);
        }
        writer.bit(true); // low_delay_hrd_flag
        writer.bit(false); // pic_struct_present_flag
        writer.bit(restriction.is_some());
        if let Some((motion_vectors_over_pic_boundaries, values)) = restriction {
            writer.bit(motion_vectors_over_pic_boundaries);
            for value in values {
                writer.ue(value);
            }
        }
        let mut nal = vec![0x67];
        nal.extend(escape(&writer.finish()));
        nal
    }

    #[test]
    fn existing_usability_information_is_copied_around_the_rewritten_restriction() {
        // The stream's own limits with a held-back output, and no restriction at all.
        let own = |reorder, buffering| Some((false, [3, 4, 9, 10, reorder, buffering]));
        for (declared, expected) in [
            (own(2, 4), own(0, 2)),
            (own(0, 5), own(0, 2)),
            (None, Some((true, [2, 1, 16, 16, 0, 2]))),
        ] {
            let (sps, rewritten) = inspect_sps(&sps_with_full_vui(declared)).unwrap();
            assert_eq!((sps.width, sps.height, sps.max_num_ref_frames), (640, 360, 2));
            assert_eq!(sps.output_delay, declared.map(|(_, values)| (values[4], values[5])));
            // Everything in front of the restriction is copied bit for bit.
            assert_eq!(rewritten, Some(sps_with_full_vui(expected)), "declared {declared:?}");
        }
        // Already immediate: no copy is made.
        assert_eq!(inspect_sps(&sps_with_full_vui(own(0, 2))).unwrap().1, None);
        assert_eq!(inspect_sps(&sps_with_full_vui(own(0, 1))).unwrap().1, None);
    }

    #[test]
    fn other_profiles_report_their_cropped_size_and_are_never_rewritten() {
        let (sps, rewritten) = inspect_sps(&hex(X264_HIGH_1918X1078)).unwrap();
        assert_eq!((sps.width, sps.height, sps.profile_idc), (1918, 1078, 100));
        assert!(sps.output_delay.is_some_and(|(reorder, _)| reorder > 0));
        assert_eq!(rewritten, None, "a stream that may reorder keeps its declaration");
    }

    /// Prints rewritten parameter sets for inspection with an external parser.
    #[test]
    #[ignore = "manual: prints fixtures for an external H.264 parser"]
    fn print_rewritten_fixtures() {
        for original in [
            hex(VIDEOTOOLBOX_1600X900),
            sps_with_full_vui(None),
            sps_with_full_vui(Some((false, [3, 4, 9, 10, 2, 4]))),
        ] {
            let (_, rewritten) = inspect_sps(&original).unwrap();
            let text = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            println!("REWRITTEN {} {}", text(&original), text(&rewritten.unwrap()));
        }
    }

    #[test]
    fn exp_golomb_and_trailing_bits_round_trip() {
        let mut writer = BitWriter::default();
        for value in [0, 1, 2, 7, 8, 254, 255, 65_535, u32::MAX - 1] {
            writer.ue(value);
        }
        writer.bits(0b101, 3);
        let bytes = writer.finish();
        let mut reader = BitReader::new(&bytes);
        for value in [0, 1, 2, 7, 8, 254, 255, 65_535, u32::MAX - 1] {
            assert_eq!(reader.ue(), Some(value));
        }
        assert_eq!(reader.bits(3), Some(0b101));
        assert_eq!(reader.bit(), Some(true), "the stop bit follows the payload");
        let mut signed = BitWriter::default();
        signed.ue(3); // +2
        signed.ue(4); // -2
        let bytes = signed.finish();
        let mut reader = BitReader::new(&bytes);
        assert_eq!((reader.se(), reader.se()), (Some(2), Some(-2)));
    }

    #[test]
    fn emulation_prevention_round_trips_and_never_leaves_a_start_code() {
        for raw in [
            vec![0, 0, 0, 1],
            vec![0, 0, 1, 0, 0, 2, 0, 0, 3, 0, 0, 0],
            vec![1, 0, 0],
            vec![0, 0, 4, 0, 0],
        ] {
            let escaped = escape(&raw);
            assert!(
                !escaped
                    .windows(3)
                    .any(|window| window == [0, 0, 0] || window == [0, 0, 1])
            );
            assert_eq!(unescape(&escaped), raw);
        }
    }

    #[test]
    fn truncated_or_foreign_units_are_rejected_instead_of_guessed() {
        let sps = hex(VIDEOTOOLBOX_1600X900);
        for length in 0..sps.len() - 1 {
            assert_eq!(inspect_sps(&sps[..length]), None, "length {length}");
        }
        assert_eq!(inspect_sps(&[0x68, 0xce, 0x3c, 0x80]), None, "a picture parameter set");
    }

    #[test]
    fn single_aggregated_and_fragmented_units_rebuild_one_annex_b_access_unit() {
        let sps = [0x67, 1, 2, 3];
        let pps = [0x68, 4];
        let mut aggregate = vec![0x78];
        for nal in [&sps[..], &pps[..]] {
            aggregate.extend((nal.len() as u16).to_be_bytes());
            aggregate.extend(nal);
        }
        let sei = [0x06, 9, 9];
        // An IDR slice (type 5, reference priority 3) of six bytes in three fragments.
        let fragments = [
            vec![0x7c, 0x85, 0xaa, 0xbb],
            vec![0x7c, 0x05, 0xcc],
            vec![0x7c, 0x45, 0xdd, 0xee],
        ];
        let payloads: Vec<&[u8]> = [&aggregate[..], &sei[..]]
            .into_iter()
            .chain(fragments.iter().map(Vec::as_slice))
            .collect();
        assert!(opens_keyframe(payloads[0]));
        assert!(!opens_keyframe(payloads[1]) && !opens_keyframe(payloads[2]));
        let unit = depacketize(payloads.into_iter()).unwrap();
        let expected: Vec<u8> = [
            &START_CODE[..],
            &sps,
            &START_CODE,
            &pps,
            &START_CODE,
            &sei,
            &START_CODE,
            &[0x65, 0xaa, 0xbb, 0xcc, 0xdd, 0xee],
        ]
        .concat();
        assert_eq!(unit.data, expected);
        assert_eq!(unit.nals.len(), 4);
        assert!(unit.is_keyframe());
        assert_eq!(unit.sps(), Some(&sps[..]));
    }

    #[test]
    fn replacing_the_sps_keeps_the_other_units_and_their_order() {
        let mut unit = depacketize([&[0x67, 1][..], &[0x68, 2], &[0x65, 3, 4]].into_iter()).unwrap();
        unit.replace_sps(&[0x67, 7, 7, 7]);
        assert_eq!(
            unit.data,
            [
                &START_CODE[..],
                &[0x67, 7, 7, 7],
                &START_CODE,
                &[0x68, 2],
                &START_CODE,
                &[0x65, 3, 4]
            ]
            .concat()
        );
        assert_eq!(unit.sps(), Some(&[0x67, 7, 7, 7][..]));
        assert!(unit.is_keyframe());
    }

    #[test]
    fn a_frame_missing_part_of_a_fragmented_unit_is_refused() {
        let start = [0x7c, 0x85, 1];
        let middle = [0x7c, 0x05, 2];
        let end = [0x7c, 0x45, 3];
        let single = [0x41, 9];
        assert!(depacketize([&start[..], &middle, &end].into_iter()).is_ok());
        assert!(depacketize([&middle[..], &end].into_iter()).is_err());
        assert!(depacketize([&start[..], &middle].into_iter()).is_err());
        assert!(depacketize([&start[..], &single].into_iter()).is_err());
        assert!(depacketize([&start[..], &start].into_iter()).is_err());
        assert!(depacketize(std::iter::empty()).is_err());
        assert!(depacketize([&[0x78, 0, 9, 1][..]].into_iter()).is_err());
    }

    #[test]
    fn a_delta_frame_is_not_a_keyframe() {
        let unit = depacketize([&[0x41, 1, 2][..]].into_iter()).unwrap();
        assert!(!unit.is_keyframe());
        assert_eq!(unit.sps(), None);
    }
}
