//! Packs painted pixels that nobody looks at for a while.
//!
//! Most of a message is one colour, so LZ4 packs its tiles to a tenth or less
//! in about a millisecond each.

/// `bytes` packed, unless that saves less than half, as with photos. `room`
/// is where they are packed first.
pub(crate) fn pack(bytes: &[u8], room: &mut Vec<u8>) -> Option<Box<[u8]>> {
    let most = lz4_flex::block::get_maximum_output_size(bytes.len());
    room.resize(room.len().max(most), 0);
    let length = lz4_flex::block::compress_into(bytes, room).ok()?;
    (length <= bytes.len() / 2).then(|| Box::from(&room[..length]))
}

/// Unpack what [`pack`] made of as many bytes as `bytes` takes.
pub(crate) fn unpack(packed: &[u8], bytes: &mut [u8]) {
    let unpacked = lz4_flex::block::decompress_into(packed, bytes);
    debug_assert!(unpacked.is_ok_and(|length| length == bytes.len()));
}
