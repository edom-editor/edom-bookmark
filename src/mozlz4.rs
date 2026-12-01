//! Mozilla's `mozlz4` files (`.jsonlz4`): the magic `mozLz40\0`, the length of the content
//! as 4 bytes little-endian, and the content as one LZ4 block. Zen keeps its pinned tabs
//! and workspaces in one (`zen-sessions.jsonlz4`). Only reading; a few lines of safe Rust
//! rather than a crate (decision 0025).

const MAGIC: &[u8] = b"mozLz40\0";

/// The content of a mozlz4 file, if it is one and says it is at most `limit` bytes long.
pub(crate) fn decode(bytes: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let rest = bytes.strip_prefix(MAGIC).ok_or("it is not a mozlz4 file")?;
    let (size, block) = rest.split_at_checked(4).ok_or("it is cut short")?;
    let size = u32::from_le_bytes(size.try_into().expect("four bytes")) as usize;
    if size > limit {
        return Err(format!("it holds {size} bytes, more than {limit}"));
    }
    let out = lz4_block(block, size)?;
    if out.len() != size {
        return Err(format!("it holds {} bytes, not {size}", out.len()));
    }
    Ok(out)
}

/// An LZ4 block (lz4's `Block_format.md`): sequences of a token, literals, and a match
/// copied from earlier output; the last sequence has literals only. At most `limit` bytes
/// come out.
fn lz4_block(input: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    const BAD: &str = "its LZ4 block is malformed";
    let mut out: Vec<u8> = Vec::with_capacity(limit);
    let mut at = 0;
    let byte = |at: &mut usize| -> Result<usize, String> {
        let b = *input.get(*at).ok_or(BAD)?;
        *at += 1;
        Ok(usize::from(b))
    };
    let length = |at: &mut usize, mut n: usize| -> Result<usize, String> {
        if n == 15 {
            loop {
                let b = byte(at)?;
                n = n.checked_add(b).ok_or(BAD)?;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while at < input.len() {
        let token = byte(&mut at)?;
        let literals = length(&mut at, token >> 4)?;
        let end = at.checked_add(literals).ok_or(BAD)?;
        let slice = input.get(at..end).ok_or(BAD)?;
        if out.len() + slice.len() > limit {
            return Err(BAD.to_owned());
        }
        out.extend_from_slice(slice);
        at = end;
        if at == input.len() {
            break;
        }
        let offset = byte(&mut at)? | byte(&mut at)? << 8;
        let matched = length(&mut at, token & 15)?.checked_add(4).ok_or(BAD)?;
        if offset == 0 || offset > out.len() || out.len() + matched > limit {
            return Err(BAD.to_owned());
        }
        // The match may overlap what it writes: copy a byte at a time.
        let from = out.len() - offset;
        for i in 0..matched {
            let b = out[from + i];
            out.push(b);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u32, block: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(block);
        bytes
    }

    // spec: packages/bookmark#R17
    #[test]
    fn literals_and_overlapping_matches() {
        // "abc", then a match of 6 at offset 3 ("abcabc"), then the literal "!".
        let block = [0x32, b'a', b'b', b'c', 3, 0, 0x10, b'!'];
        assert_eq!(decode(&file(10, &block), 100).unwrap(), b"abcabcabc!");
        // Long literal runs use extra length bytes.
        let text = vec![b'x'; 300];
        let mut block = vec![0xf0, 255, 30];
        block.extend_from_slice(&text);
        assert_eq!(decode(&file(300, &block), 1000).unwrap(), text);
    }

    // spec: packages/bookmark#R17
    #[test]
    fn malformed_input_is_refused() {
        assert!(decode(b"not one", 100).is_err());
        assert!(decode(&file(10, &[0x32, b'a']), 100).is_err(), "cut short");
        assert!(
            decode(&file(10, &[0x10, b'a', 5, 0]), 100).is_err(),
            "offset too far"
        );
        assert!(decode(&file(10, &[0x10, b'a']), 5).is_err(), "too large");
        assert!(
            decode(&file(3, &[0x10, b'a']), 100).is_err(),
            "size mismatch"
        );
    }
}
