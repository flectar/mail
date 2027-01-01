//! Signed eContent is explicit, encryptedContent implicit. Both are OCTET
//! STRINGs and must obey the same limits on streamed BER (RFC 5652 §2).

use super::{Failure, Result};
use der::{
    Decode, DecodeValue, ErrorKind, FixedTag, Header, Reader, SliceReader, Tag, TagMode, TagNumber,
    asn1::OctetString,
};

pub(super) fn content(reader: &mut SliceReader<'_>, mode: TagMode) -> Result<Option<Vec<u8>>> {
    reader
        .context_specific::<Content>(TagNumber(0), mode)
        .map(|field| field.map(|content| content.0.into_bytes().into_vec()))
        .map_err(|error| match error.kind() {
            ErrorKind::NestingDepth => Failure::Limit,
            ErrorKind::Noncanonical { .. } | ErrorKind::IndefiniteLength => Failure::Unsupported,
            _ => Failure::Malformed,
        })
}

struct Content(OctetString);

impl FixedTag for Content {
    const TAG: Tag = Tag::OctetString;
}

impl<'a> DecodeValue<'a> for Content {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, header: Header) -> der::Result<Self> {
        if header.is_constructed() {
            // der 0.8.3 compares only the tag when joining pieces. In BER
            // that loses the constructed bit, including for a definite
            // length piece. Check every header within this value first.
            let mut pieces = reader.clone();
            while !pieces.is_finished() {
                let piece = Header::decode(&mut pieces)?;
                piece.tag().assert_eq(Tag::OctetString)?;
                if piece.is_constructed() {
                    return Err(pieces.error(piece.tag().non_canonical_error()));
                }
                pieces.read_slice(piece.length())?;
            }
        }
        OctetString::decode_value(reader, header).map(Self)
    }
}
