//! Вариабируемое целое (varint) и дельта-кодирование отсортированных списков.
//!
//! Используется форматом индекса; декодер строго проверяет границы и монотонность,
//! чтобы повреждённый файл не превращался в некорректные поисковые списки.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    UnexpectedEof,
    Overflow,
    NonCanonical,
    NonMonotonic,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            DecodeError::UnexpectedEof => "truncated varint",
            DecodeError::Overflow => "varint overflow",
            DecodeError::NonCanonical => "non-canonical varint",
            DecodeError::NonMonotonic => "delta-encoded values are not strictly increasing",
        };
        f.write_str(text)
    }
}

impl std::error::Error for DecodeError {}

/// Кодирует `u64` в канонический LEB128 (младшие группы бит первыми).
pub fn encode_uvarint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Декодирует канонический LEB128, сдвигая курсор.
pub fn decode_uvarint(data: &[u8], cursor: &mut usize) -> Result<u64, DecodeError> {
    let mut value = 0u64;
    let mut shift = 0usize;
    loop {
        let byte = *data.get(*cursor).ok_or(DecodeError::UnexpectedEof)?;
        *cursor += 1;
        if shift >= 64 {
            return Err(DecodeError::Overflow);
        }
        if byte == 0 && shift > 0 {
            return Err(DecodeError::NonCanonical);
        }
        if shift == 63 && (byte & 0x7f) > 1 {
            return Err(DecodeError::Overflow);
        }
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

/// Кодирует неубывающую последовательность как первую величину и дельты.
pub fn encode_delta_sorted(values: &[u64], out: &mut Vec<u8>) {
    let mut previous = 0u64;
    for value in values {
        encode_uvarint(value - previous, out);
        previous = *value;
    }
}

/// Восстанавливает строго возрастающую последовательность из дельт.
pub fn decode_delta_sorted(
    data: &[u8],
    cursor: &mut usize,
    count: usize,
) -> Result<Vec<u64>, DecodeError> {
    let mut values = Vec::new();
    let mut previous = 0u64;
    for index in 0..count {
        let delta = decode_uvarint(data, cursor)?;
        let value = previous.checked_add(delta).ok_or(DecodeError::Overflow)?;
        if index > 0 && delta == 0 {
            return Err(DecodeError::NonMonotonic);
        }
        values.push(value);
        previous = value;
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_boundaries() {
        for value in [0u64, 1, 127, 128, 255, 16_383, 16_384, u64::MAX] {
            let mut bytes = Vec::new();
            encode_uvarint(value, &mut bytes);
            let mut cursor = 0;
            assert_eq!(decode_uvarint(&bytes, &mut cursor), Ok(value));
            assert_eq!(cursor, bytes.len());
        }
    }

    #[test]
    fn rejects_broken_varints() {
        let mut cursor = 0;
        assert_eq!(
            decode_uvarint(&[], &mut cursor),
            Err(DecodeError::UnexpectedEof)
        );
        let mut cursor = 0;
        assert_eq!(
            decode_uvarint(&[0x80, 0x00], &mut cursor),
            Err(DecodeError::NonCanonical)
        );
        let mut cursor = 0;
        assert_eq!(
            decode_uvarint(&[0x80; 11], &mut cursor),
            Err(DecodeError::Overflow)
        );
        for tail in [0x7f, 0x02] {
            let mut bytes = vec![0x80; 9];
            bytes.push(tail);
            let mut cursor = 0;
            assert_eq!(
                decode_uvarint(&bytes, &mut cursor),
                Err(DecodeError::Overflow),
                "tail {tail:#04x} must not silently truncate"
            );
        }
    }

    #[test]
    fn delta_rejects_repeated_value() {
        let values = [0u64, 1, 5, 5, 300, 100_000];
        let mut bytes = Vec::new();
        encode_delta_sorted(&values, &mut bytes);
        let mut cursor = 0;
        assert_eq!(
            decode_delta_sorted(&bytes, &mut cursor, values.len()),
            Err(DecodeError::NonMonotonic)
        );
    }

    #[test]
    fn delta_strictly_increasing_round_trip() {
        let values = [0u64, 1, 5, 300, 100_000];
        let mut bytes = Vec::new();
        encode_delta_sorted(&values, &mut bytes);
        let mut cursor = 0;
        assert_eq!(
            decode_delta_sorted(&bytes, &mut cursor, values.len()).unwrap(),
            values
        );
    }

    #[test]
    fn delta_rejects_zero_delta() {
        let mut bytes = Vec::new();
        encode_uvarint(1, &mut bytes);
        encode_uvarint(0, &mut bytes);
        let mut cursor = 0;
        assert_eq!(
            decode_delta_sorted(&bytes, &mut cursor, 2),
            Err(DecodeError::NonMonotonic)
        );
    }
}
