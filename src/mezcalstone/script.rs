//! OP_RETURN payload extraction, as bitcoinjs-lib 6.1.7 `script.decompile`
//! followed by the canonical `getOpReturnPayload` does it.

const OP_RETURN: u8 = 0x6a;
const OP_PUSHDATA1: u8 = 0x4c;
const OP_PUSHDATA2: u8 = 0x4d;
const OP_PUSHDATA4: u8 = 0x4e;

/// The script the canonical indexer treats as carrying a mezcalstone:
/// Core labels it `nulldata` or its asm starts with `OP_RETURN`, which both
/// reduce to "the first byte is OP_RETURN".
#[inline]
pub fn is_op_return(script: &[u8]) -> bool {
    script.first() == Some(&OP_RETURN)
}

/// Concatenation of every data push after the leading OP_RETURN.
///
/// `None` is the canonical "payload error" (the transaction becomes a bare
/// cenotaph): the script does not decompile, or it holds no data push.
///
/// bitcoinjs decompiles *minimally*: an empty push, a one-byte push of 1..=16
/// and a one-byte push of 0x81 are turned back into their opcodes, so they are
/// not data and never reach the payload.
pub fn op_return_payload(script: &[u8]) -> Option<Vec<u8>> {
    if !is_op_return(script) {
        return None;
    }
    let mut payload = Vec::new();
    let mut any = false;
    let mut i = 1;
    while i < script.len() {
        let op = script[i];
        if op == 0 || op > OP_PUSHDATA4 {
            i += 1; // a plain opcode
            continue;
        }
        let (len, header) = match op {
            OP_PUSHDATA1 => (*script.get(i + 1)? as usize, 2),
            OP_PUSHDATA2 => {
                (u16::from_le_bytes(script.get(i + 1..i + 3)?.try_into().ok()?) as usize, 3)
            }
            OP_PUSHDATA4 => {
                (u32::from_le_bytes(script.get(i + 1..i + 5)?.try_into().ok()?) as usize, 5)
            }
            n => (n as usize, 1),
        };
        i += header;
        let data = script.get(i..i.checked_add(len)?)?;
        i += len;
        let minimal_opcode = data.is_empty()
            || (data.len() == 1 && ((1..=16).contains(&data[0]) || data[0] == 0x81));
        if !minimal_opcode {
            payload.extend_from_slice(data);
            any = true;
        }
    }
    any.then_some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    #[test]
    fn payloads() {
        assert_eq!(op_return_payload(&h("6a026869")), Some(b"hi".to_vec()));
        // two pushes are concatenated, opcodes between them are skipped
        assert_eq!(op_return_payload(&h("6a5d016801694c016a")), Some(b"hij".to_vec()));
        // OP_RETURN alone, or only minimal-opcode pushes: no payload
        assert_eq!(op_return_payload(&h("6a")), None);
        assert_eq!(op_return_payload(&h("6a0105")), None);
        assert_eq!(op_return_payload(&h("6a0181")), None);
        assert_eq!(op_return_payload(&h("6a4c00")), None);
        assert_eq!(op_return_payload(&h("6a0111")), Some(vec![0x11]));
        // truncated pushes do not decompile
        assert_eq!(op_return_payload(&h("6a05aabb")), None);
        assert_eq!(op_return_payload(&h("6a4c")), None);
        assert_eq!(op_return_payload(&h("6a4d01")), None);
        assert_eq!(op_return_payload(&h("51026869")), None);
    }
}
