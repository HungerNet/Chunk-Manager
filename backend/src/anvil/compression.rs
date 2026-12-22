use std::io::Read;
use xxhash_rust::xxh32::xxh32;

#[derive(Debug, Eq, PartialEq)]
pub enum DecodeError {
    Invalid(String),
    /// Written by a mod or a newer version. Says nothing about whether the data is damaged.
    Unsupported(u8),
    TooLarge,
}

pub fn name(id: u8) -> &'static str {
    match id {
        1 => "Gzip",
        2 => "Zlib",
        3 => "None",
        4 => "LZ4",
        127 => "Custom",
        _ => "Unknown",
    }
}

/// Decompresses a chunk, giving up once it grows past `limit`.
pub fn decode(id: u8, data: &[u8], limit: usize) -> Result<Vec<u8>, DecodeError> {
    match id {
        1 => read_limited(flate2::read::GzDecoder::new(data), limit),
        2 => read_limited(flate2::read::ZlibDecoder::new(data), limit),
        3 if data.len() > limit => Err(DecodeError::TooLarge),
        3 => Ok(data.to_vec()),
        4 => decode_lz4(data, limit),
        _ => Err(DecodeError::Unsupported(id)),
    }
}

fn read_limited(reader: impl Read, limit: usize) -> Result<Vec<u8>, DecodeError> {
    let mut decoded = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(|error| DecodeError::Invalid(error.to_string()))?;

    match decoded.len() > limit {
        true => Err(DecodeError::TooLarge),
        false => Ok(decoded),
    }
}

fn invalid(reason: &str) -> DecodeError {
    DecodeError::Invalid(reason.into())
}

/// Decodes the block stream of the lz4-java library, which is not the usual LZ4 frame format.
///
/// Each block has a magic number, a token with its method, both lengths, and a checksum.
fn decode_lz4(mut data: &[u8], limit: usize) -> Result<Vec<u8>, DecodeError> {
    const MAGIC: &[u8] = b"LZ4Block";
    const HEADER: usize = 21;
    const SEED: u32 = 0x9747_b28c;
    const RAW: u8 = 0x10;
    const COMPRESSED: u8 = 0x20;
    const MAX_BLOCK: usize = 32 * 1024 * 1024;

    let mut decoded = Vec::new();
    loop {
        let (header, rest) = data
            .split_at_checked(HEADER)
            .ok_or_else(|| invalid("the LZ4 stream ends too early"))?;
        if !header.starts_with(MAGIC) {
            return Err(invalid("an LZ4 block has no valid header"));
        }
        let word = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let (method, stored, size, checksum) = (
            header[8] & 0xf0,
            word(9) as usize,
            word(13) as usize,
            word(17),
        );

        // An empty block marks the end.
        if size == 0 {
            return match stored == 0 && checksum == 0 {
                true => Ok(decoded),
                false => Err(invalid("the LZ4 stream has an invalid end")),
            };
        }
        if size > MAX_BLOCK {
            return Err(invalid("an LZ4 block has an impossible size"));
        }
        if decoded.len() + size > limit {
            return Err(DecodeError::TooLarge);
        }

        let (block, rest) = rest
            .split_at_checked(stored)
            .ok_or_else(|| invalid("an LZ4 block is cut off"))?;
        let start = decoded.len();
        match method {
            RAW if stored == size => decoded.extend_from_slice(block),
            COMPRESSED => decode_lz4_block(block, &mut decoded, start, size)
                .ok_or_else(|| invalid("an LZ4 block is damaged"))?,
            _ => return Err(invalid("an LZ4 block has an unknown method")),
        }
        // The library drops the upper four bits.
        if xxh32(&decoded[start..], SEED) & 0x0fff_ffff != checksum {
            return Err(invalid("the checksum of an LZ4 block does not match"));
        }
        data = rest;
    }
}

/// Appends exactly `size` bytes to `output`, whose block starts at `start`.
fn decode_lz4_block(
    mut input: &[u8],
    output: &mut Vec<u8>,
    start: usize,
    size: usize,
) -> Option<()> {
    fn length(input: &mut &[u8], nibble: u8) -> Option<usize> {
        let mut length = usize::from(nibble);
        if nibble == 15 {
            loop {
                let (&byte, rest) = input.split_first()?;
                *input = rest;
                length += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        Some(length)
    }

    let end = start + size;
    loop {
        let (&token, rest) = input.split_first()?;
        input = rest;

        let literals = length(&mut input, token >> 4)?;
        let (copied, rest) = input.split_at_checked(literals)?;
        if output.len() + literals > end {
            return None;
        }
        output.extend_from_slice(copied);
        input = rest;
        // The last sequence has no match.
        if input.is_empty() {
            return (output.len() == end).then_some(());
        }

        let (distance, rest) = input.split_at_checked(2)?;
        let distance = usize::from(u16::from_le_bytes([distance[0], distance[1]]));
        input = rest;
        let matched = length(&mut input, token & 15)? + 4;
        if distance == 0 || distance > output.len() - start || output.len() + matched > end {
            return None;
        }
        // Copied one by one because a match can overlap the bytes it produces.
        for _ in 0..matched {
            output.push(output[output.len() - distance]);
        }
    }
}

#[cfg(test)]
pub mod fixtures {
    use std::io::Write;

    pub fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    pub fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::{fixtures::*, *};

    const LIMIT: usize = 1024 * 1024;

    /// Written by lz4-java's `LZ4BlockOutputStream`, the class Minecraft uses.
    const LZ4: &[u8] = include_bytes!("../../fixtures/lz4-java.bin");

    fn sample() -> Vec<u8> {
        // More than one 64 KiB block, with parts that repeat and parts that do not.
        (0..100_000u32)
            .map(|index| match index % 1000 {
                0..950 => 7,
                _ => (index.wrapping_mul(2_654_435_761) >> 24) as u8,
            })
            .collect()
    }

    #[test]
    fn decodes_every_format() {
        let data = sample();
        assert_eq!(decode(1, &gzip(&data), LIMIT).unwrap(), data);
        assert_eq!(decode(2, &zlib(&data), LIMIT).unwrap(), data);
        assert_eq!(decode(3, &data, LIMIT).unwrap(), data);
        assert!(decode(4, LZ4, LIMIT).unwrap() == data);
    }

    #[test]
    fn unknown_formats_are_not_called_damaged() {
        assert_eq!(decode(127, &[1], LIMIT), Err(DecodeError::Unsupported(127)));
        assert_eq!(decode(0, &[1], LIMIT), Err(DecodeError::Unsupported(0)));
    }

    #[test]
    fn stops_at_the_limit() {
        let bomb = zlib(&vec![0; 10 * LIMIT]);
        assert_eq!(decode(2, &bomb, LIMIT), Err(DecodeError::TooLarge));
        assert_eq!(decode(4, LZ4, 1000), Err(DecodeError::TooLarge));
        assert_eq!(decode(3, &[0; 11], 10), Err(DecodeError::TooLarge));
    }

    #[test]
    fn detects_damage() {
        for (id, data) in [
            (1, gzip(&sample())),
            (2, zlib(&sample())),
            (4, LZ4.to_vec()),
        ] {
            for cut in [0, 1, 20, data.len() / 2, data.len() - 1] {
                assert!(
                    matches!(
                        decode(id, &data[..cut], LIMIT),
                        Err(DecodeError::Invalid(_))
                    ),
                    "format {id} cut at {cut}"
                );
            }

            let mut damaged = data.clone();
            let middle = damaged.len() / 2;
            damaged[middle] ^= 0x55;
            assert!(decode(id, &damaged, LIMIT).is_err(), "format {id}");
        }
    }

    #[test]
    fn survives_any_changed_byte_in_lz4() {
        for index in (0..LZ4.len()).step_by(LZ4.len() / 1500) {
            let mut damaged = LZ4.to_vec();
            damaged[index] = !damaged[index];
            let _ = decode(4, &damaged, LIMIT);
        }
    }
}
