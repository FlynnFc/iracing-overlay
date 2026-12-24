// Rust guideline compliant 2026-02-16

//! The `TrackIR` client protocol's byte formats, as the sim expects them.
//!
//! Everything here is a protocol fact read from opentrack's
//! `contrib/npclient/npclient.c` (the reference the plan names) and written
//! again in Rust: the 68-byte pose record and where its fields sit, the
//! checksum the record carries, the per-game obfuscation some titles expect,
//! and the two signature strings `NP_GetSignature` hands back. All of it is
//! pure — no statics, no I/O — so all of it is unit-tested.
//!
//! The record, little-endian, with no padding:
//!
//! | Offset | Field | Type |
//! | --- | --- | --- |
//! | 0 | status | `i16` (0 OK, 1 disabled) |
//! | 2 | frame | `i16`, a wrapping counter |
//! | 4 | checksum | `u32`, over the record with this field zero |
//! | 8 | roll, pitch, yaw, tx, ty, tz | `f32` × 6, ±16383 |
//! | 32 | padding | `f32` × 9, zero |

/// Size of the record `NP_GetData` fills.
pub(crate) const RECORD_SIZE: usize = 68;

/// Size of the struct `NP_GetData`'s sibling `NP_GetSignature` fills: two
/// 200-byte NUL-padded strings, the DLL's and the application's.
pub(crate) const SIGNATURE_SIZE: usize = 400;

/// The interface version `NP_QueryVersion` reports, as `TrackIR` 5 does.
pub(crate) const INTERFACE_VERSION: u16 = 0x0500;

/// The record status for live data.
pub(crate) const STATUS_OK: i16 = 0;

/// The record status for "no data": the sim keeps its own view.
pub(crate) const STATUS_DISABLED: i16 = 1;

/// Where the six axes start in the record.
const AXES_OFFSET: usize = 8;

/// Where the checksum sits in the record.
const CHECKSUM_OFFSET: usize = 4;

/// Half of [`SIGNATURE_SIZE`]: where the application's string starts.
const SIGNATURE_HALF: usize = SIGNATURE_SIZE / 2;

/// One title's obfuscation key, as opentrack's game list carries it.
///
/// A non-zero table means the title expects [`enhance`] applied to every
/// record after its checksum; an all-zero table means it does not. Kept as
/// data so another sim can be added by a row here, not by code.
#[derive(Debug)]
struct GameKey {
    /// The id the title passes to `NP_RegisterProgramProfileID`.
    game_id: u32,
    /// The eight key bytes; all zero for "no obfuscation".
    table: [u8; 8],
}

/// The titles this DLL knows the key of.
///
/// iRacing is 14101, and opentrack's `facetracknoir supported games.csv`
/// lists it as a `V160` title, which its `csv.cpp` gives an all-zero key: no
/// obfuscation. An unknown title gets none either.
static GAME_KEYS: [GameKey; 1] = [GameKey { game_id: 14101, table: [0; 8] }];

/// The obfuscation table for `game_id`, if that title uses one.
pub(crate) fn key_for(game_id: u32) -> Option<&'static [u8; 8]> {
    GAME_KEYS
        .iter()
        .find(|key| key.game_id == game_id)
        .map(|key| &key.table)
        .filter(|table| table.iter().any(|byte| *byte != 0))
}

/// Builds the record the sim receives.
///
/// `axes` is `[roll, pitch, yaw, tx, ty, tz]` in `TrackIR` units. The checksum
/// is computed over the finished record with its own field zero, then written
/// in; a title with a key gets the whole record obfuscated after that, as
/// opentrack's client does.
pub(crate) fn record(status: i16, frame: i16, axes: [f32; 6], key: Option<&[u8; 8]>) -> [u8; RECORD_SIZE] {
    let mut bytes = [0_u8; RECORD_SIZE];
    bytes[0..2].copy_from_slice(&status.to_le_bytes());
    bytes[2..4].copy_from_slice(&frame.to_le_bytes());
    for (slot, axis) in bytes[AXES_OFFSET..AXES_OFFSET + 24].chunks_exact_mut(4).zip(axes) {
        slot.copy_from_slice(&axis.to_le_bytes());
    }
    let sum = checksum(&bytes);
    bytes[CHECKSUM_OFFSET..CHECKSUM_OFFSET + 4].copy_from_slice(&sum.to_le_bytes());
    if let Some(table) = key {
        enhance(&mut bytes, *table);
    }
    bytes
}

/// The `TrackIR` 5 record checksum, `cksum` in opentrack's `npclient.c`.
///
/// Arithmetic is 32-bit signed and wrapping, shifts right are arithmetic, and
/// the words are read as *signed* 16- and 8-bit values — exactly the C, so the
/// sim computes the same number. The tail cases only run for lengths that are
/// not a multiple of four, which the 68-byte record never is; they are ported
/// (and tested) anyway so the routine is the routine.
pub(crate) fn checksum(bytes: &[u8]) -> u32 {
    if bytes.is_empty() {
        return 0;
    }
    let mut sum = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
    let mut blocks = bytes.chunks_exact(4);
    for block in blocks.by_ref() {
        let low = i32::from(i16::from_le_bytes([block[0], block[1]]));
        let mut high = i32::from(i16::from_le_bytes([block[2], block[3]]));
        sum = sum.wrapping_add(low);
        high ^= sum << 5;
        high <<= 11;
        sum ^= high;
        sum = sum.wrapping_add(sum >> 11);
    }
    let tail = match *blocks.remainder() {
        [first, second, third] => {
            sum = sum.wrapping_add(i32::from(i16::from_le_bytes([first, second])));
            let mixed = (i32::from(i8::from_le_bytes([third])) << 2) ^ sum;
            sum ^= mixed << 16;
            sum >> 11
        }
        [first, second] => {
            sum = sum.wrapping_add(i32::from(i16::from_le_bytes([first, second])));
            sum ^= sum << 11;
            sum >> 17
        }
        [only] => {
            sum = sum.wrapping_add(i32::from(i8::from_le_bytes([only])));
            sum ^= sum << 10;
            sum >> 1
        }
        _ => 0,
    };
    sum = sum.wrapping_add(tail);
    sum ^= sum << 3;
    sum = sum.wrapping_add(sum >> 5);
    sum ^= sum << 4;
    sum = sum.wrapping_add(sum >> 17);
    sum ^= sum << 25;
    sum = sum.wrapping_add(sum >> 6);
    sum.cast_unsigned()
}

/// The per-title record obfuscation, `enhance` in opentrack's `npclient.c`.
///
/// Walks the record from its last byte to its first, XOR-ing each with the
/// next key byte and a running carry seeded at `0x88`; the carry then adds the
/// byte's index and its original value, modulo 256.
pub(crate) fn enhance(bytes: &mut [u8], table: [u8; 8]) {
    let mut carry: u8 = 0x88;
    for (step, (index, byte)) in bytes.iter_mut().enumerate().rev().enumerate() {
        let original = *byte;
        *byte = original ^ table[step % table.len()] ^ carry;
        carry = carry.wrapping_add(index.to_le_bytes()[0]).wrapping_add(original);
    }
}

/// The two signature strings `NP_GetSignature` returns, NUL-padded.
///
/// Kept XOR-split across two tables each, as opentrack's client keeps them,
/// and decoded only when asked: the plaintext never sits in the DLL's data.
/// `black_box` stops the compiler folding the XOR back into a constant.
pub(crate) fn signature() -> [u8; SIGNATURE_SIZE] {
    let mut decoded = [0_u8; SIGNATURE_SIZE];
    let (dll, app) = decoded.split_at_mut(SIGNATURE_HALF);
    xor_into(dll, std::hint::black_box(&DLL_SIGNATURE_A), &DLL_SIGNATURE_B);
    xor_into(app, std::hint::black_box(&APP_SIGNATURE_A), &APP_SIGNATURE_B);
    decoded
}

/// Writes `left ^ right` into `target`, as far as the shortest of the three.
fn xor_into(target: &mut [u8], left: &[u8], right: &[u8]) {
    for ((slot, a), b) in target.iter_mut().zip(left).zip(right) {
        *slot = a ^ b;
    }
}

// The four tables below were extracted from `npclient.c` by script, not
// retyped: `part1_2`/`part1_1` (the DLL string) and `part2_1`/`part2_2` (the
// application string), each up to its last explicit byte — the rest of each
// 200-byte C array is zero, and so is the rest of the decoded half here.

/// First half of the DLL signature's XOR split (`part1_2`).
const DLL_SIGNATURE_A: [u8; 107] = [
    0x6d, 0x0b, 0xab, 0x56, 0x74, 0xe6, 0x1c, 0xff, 0x24, 0xe8, 0x34, 0x8f, 0x00, 0x63, 0xed, 0x47, 0x5d, 0x9b, 0xe1,
    0xe0, 0x1d, 0x02, 0x31, 0x22, 0x89, 0xac, 0x1f, 0xc0, 0xbd, 0x29, 0x13, 0x23, 0x3e, 0x98, 0xdd, 0xd0, 0x2a, 0x98,
    0x7d, 0x29, 0xff, 0x2a, 0x7a, 0x86, 0x6c, 0x39, 0x22, 0x3b, 0x86, 0x86, 0xfa, 0x78, 0x31, 0xc3, 0x54, 0xa4, 0x78,
    0xaa, 0xc3, 0xca, 0x77, 0x32, 0xd3, 0x67, 0xbd, 0x94, 0x9d, 0x7e, 0x6d, 0x31, 0x6b, 0xa1, 0xc3, 0x14, 0x8c, 0x17,
    0xb5, 0x64, 0x51, 0x5b, 0x79, 0x51, 0xa8, 0xcf, 0x5d, 0x1a, 0xb4, 0x84, 0x9c, 0x29, 0xf0, 0xe6, 0x69, 0x73, 0x66,
    0x0e, 0x4b, 0x3c, 0x7d, 0x99, 0x8b, 0x4e, 0x7d, 0xaf, 0x86, 0x92, 0xff,
];

/// Second half of the DLL signature's XOR split (`part1_1`).
const DLL_SIGNATURE_B: [u8; 107] = [
    0x1d, 0x79, 0xce, 0x35, 0x1d, 0x95, 0x79, 0xdf, 0x4c, 0x8d, 0x55, 0xeb, 0x20, 0x17, 0x9f, 0x26, 0x3e, 0xf0, 0x88,
    0x8e, 0x7a, 0x08, 0x11, 0x52, 0xfc, 0xd8, 0x3f, 0xb9, 0xd2, 0x5c, 0x61, 0x03, 0x56, 0xfd, 0xbc, 0xb4, 0x0a, 0xf1,
    0x13, 0x5d, 0x90, 0x0a, 0x0e, 0xee, 0x09, 0x19, 0x45, 0x5a, 0xeb, 0xe3, 0xf0, 0x58, 0x5f, 0xac, 0x23, 0x84, 0x1f,
    0xc5, 0xe3, 0xa6, 0x18, 0x5d, 0xb8, 0x47, 0xdc, 0xe6, 0xf2, 0x0b, 0x03, 0x55, 0x61, 0xab, 0xe3, 0x57, 0xe3, 0x67,
    0xcc, 0x16, 0x38, 0x3c, 0x11, 0x25, 0x88, 0x8a, 0x24, 0x7f, 0xf7, 0xeb, 0xf2, 0x5d, 0x82, 0x89, 0x05, 0x53, 0x32,
    0x6b, 0x28, 0x54, 0x13, 0xf6, 0xe7, 0x21, 0x1a, 0xc6, 0xe3, 0xe1, 0xff,
];

/// First half of the application signature's XOR split (`part2_1`).
const APP_SIGNATURE_A: [u8; 99] = [
    0x8b, 0x84, 0xfc, 0x8c, 0x71, 0xb5, 0xd9, 0xaa, 0xda, 0x32, 0xc7, 0xe9, 0x0c, 0x20, 0x40, 0xd4, 0x4b, 0x02, 0x89,
    0xca, 0xde, 0x61, 0x9d, 0xfb, 0xb3, 0x8c, 0x97, 0x8a, 0x13, 0x6a, 0x0f, 0xf8, 0xf8, 0x0d, 0x65, 0x1b, 0xe3, 0x05,
    0x1e, 0xb6, 0xf6, 0xd9, 0x13, 0xad, 0xeb, 0x38, 0xdd, 0x86, 0xfc, 0x59, 0x2e, 0xf6, 0x2e, 0xf4, 0xb0, 0xb0, 0xfd,
    0xb0, 0x70, 0x23, 0xfb, 0xc9, 0x1a, 0x50, 0x89, 0x92, 0xf0, 0x01, 0x09, 0xa1, 0xfd, 0x5b, 0x19, 0x29, 0x73, 0x59,
    0x2b, 0x81, 0x83, 0x9e, 0x11, 0xf3, 0xa2, 0x1f, 0xc8, 0x24, 0x53, 0x60, 0x0a, 0x42, 0x78, 0x7a, 0x39, 0xea, 0xc1,
    0x59, 0xad, 0xc5, 0x00,
];

/// Second half of the application signature's XOR split (`part2_2`).
const APP_SIGNATURE_B: [u8; 99] = [
    0xe3, 0xe5, 0x8e, 0xe8, 0x06, 0xd4, 0xab, 0xcf, 0xfa, 0x51, 0xa6, 0x84, 0x69, 0x52, 0x21, 0xde, 0x6b, 0x71, 0xe6,
    0xac, 0xaa, 0x16, 0xfc, 0x89, 0xd6, 0xac, 0xe7, 0xf8, 0x7c, 0x09, 0x6a, 0x8b, 0x8b, 0x64, 0x0b, 0x7c, 0xc3, 0x61,
    0x7f, 0xc2, 0x97, 0xd3, 0x33, 0xd9, 0x99, 0x59, 0xbe, 0xed, 0xdc, 0x2c, 0x5d, 0x93, 0x5c, 0xd4, 0xdd, 0xdf, 0x8b,
    0xd5, 0x1d, 0x46, 0x95, 0xbd, 0x10, 0x5a, 0xa9, 0xd1, 0x9f, 0x71, 0x70, 0xd3, 0x94, 0x3c, 0x71, 0x5d, 0x53, 0x1c,
    0x52, 0xe4, 0xc0, 0xf1, 0x7f, 0x87, 0xd0, 0x70, 0xa4, 0x04, 0x07, 0x05, 0x69, 0x2a, 0x16, 0x15, 0x55, 0x85, 0xa6,
    0x30, 0xc8, 0xb6, 0x00,
];

#[cfg(test)]
mod tests {
    use super::*;

    // Every expected checksum below was computed by an independent emulation
    // of `cksum` from `npclient.c` (32-bit wrapping signed arithmetic,
    // arithmetic right shifts, signed 16/8-bit loads — MSVC's semantics) and is
    // pinned here so the Rust port can never drift from the C.

    #[test]
    fn checksum_of_a_four_byte_block() {
        assert_eq!(checksum(&[0x01, 0x02, 0x03, 0x04]), 0xafef_7d13);
    }

    #[test]
    fn checksum_reads_words_as_signed() {
        assert_eq!(checksum(&[0xff, 0xff, 0x80, 0x80]), 0x4567_1cdb);
    }

    #[test]
    fn checksum_tail_cases() {
        assert_eq!(checksum(&[0x9c]), 0x8d43_8f8e, "one trailing byte");
        assert_eq!(checksum(&[0x34, 0xf2]), 0x10a7_bc1e, "two trailing bytes");
        assert_eq!(checksum(&[0x10, 0x80, 0xfe]), 0x9491_1c00, "three trailing bytes");
        assert_eq!(checksum(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x86, 0xff]), 0x3000_fac0, "a block then three");
        assert_eq!(checksum(&[]), 0, "nothing sums to nothing");
    }

    #[test]
    fn checksum_of_an_all_zero_record() {
        assert_eq!(checksum(&[0; RECORD_SIZE]), 0xbe74_85c2);
    }

    #[test]
    fn a_live_record_carries_its_fields_and_checksum() {
        let bytes = record(STATUS_OK, 7, [100.0, -2048.5, 16383.0, -16383.0, 0.25, 1234.0], None);
        assert_eq!(&bytes[0..4], &[0, 0, 7, 0]);
        assert_eq!(&bytes[8..12], &100.0_f32.to_le_bytes());
        assert_eq!(&bytes[28..32], &1234.0_f32.to_le_bytes());
        assert!(bytes[32..].iter().all(|byte| *byte == 0), "padding is zero");
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 0x3ec2_65fb);
    }

    #[test]
    fn a_disabled_record_is_checksummed_too() {
        let bytes = record(STATUS_DISABLED, -1, [0.0; 6], None);
        assert_eq!(&bytes[0..4], &[1, 0, 0xff, 0xff]);
        assert_eq!(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]), 0xcbd0_0626);
    }

    #[test]
    fn enhance_matches_the_c_routine() {
        let mut bytes: Vec<u8> = (0..16).collect();
        enhance(&mut bytes, [1, 2, 3, 4, 5, 6, 7, 8]);
        let expected: [u8; 16] =
            [0x70, 0x70, 0x76, 0x6a, 0x64, 0x5c, 0x4a, 0x46, 0x30, 0x10, 0x06, 0xfa, 0xd4, 0xcc, 0xaa, 0x86];
        assert_eq!(bytes, expected);
    }

    #[test]
    fn iracing_is_not_obfuscated_and_unknown_titles_are_not_either() {
        assert_eq!(key_for(14101), None);
        assert_eq!(key_for(0), None);
        let keyed = record(STATUS_OK, 1, [1.0; 6], key_for(14101));
        assert_eq!(keyed, record(STATUS_OK, 1, [1.0; 6], None));
    }

    #[test]
    fn the_signature_decodes_to_the_trackir_strings() {
        let decoded = signature();
        let (dll, app) = decoded.split_at(SIGNATURE_HALF);
        let text = |half: &[u8]| {
            let end = half.iter().position(|byte| *byte == 0).unwrap_or(half.len());
            assert!(half[end..].iter().all(|byte| *byte == 0), "NUL-padded to the end");
            String::from_utf8(half[..end].to_vec()).expect("the signature is ASCII")
        };
        assert_eq!(
            text(dll),
            "precise head tracking\n put your head into the game\n now go look around\n\n Copyright EyeControl Technologies"
        );
        assert_eq!(
            text(app),
            "hardware camera\n software processing data\n track user movement\n\n Copyright EyeControl Technologies"
        );
    }
}
