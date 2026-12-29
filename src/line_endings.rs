//! ViewKit edits LF internally. Keep the on-disk convention with each document.
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Ending {
    #[default]
    Lf,
    CrLf,
    Cr,
}

#[derive(Clone, Default)]
pub(super) struct LineEndings {
    first: Ending,
    // Only mixed documents need a per-break map. Snapshots share it with the worker.
    mixed: Option<Arc<Vec<Ending>>>,
}

#[derive(Debug, PartialEq)]
pub(super) enum SaveError {
    TooLarge,
    OutOfMemory,
}

impl LineEndings {
    pub(super) fn detect(text: &str) -> Result<Self, std::collections::TryReserveError> {
        if !text.contains('\r') {
            return Ok(Self::default());
        }
        let mut bytes = text.bytes().peekable();
        let breaks = std::iter::from_fn(|| match bytes.find(|b| matches!(b, b'\r' | b'\n'))? {
            b'\n' => Some(Ending::Lf),
            _ if bytes.next_if_eq(&b'\n').is_some() => Some(Ending::CrLf),
            _ => Some(Ending::Cr),
        });
        let mut first = Ending::Lf;
        let mut mixed = None;
        for (i, end) in breaks.enumerate() {
            if i == 0 {
                first = end;
            }
            if first != end || mixed.is_some() {
                let map = mixed.get_or_insert_with(Vec::new);
                if map.is_empty() {
                    map.try_reserve_exact(i + 1)?;
                    map.resize(i, first);
                } else {
                    map.try_reserve(1)?;
                }
                map.push(end);
            }
        }
        Ok(Self {
            first,
            mixed: mixed.map(Arc::new),
        })
    }

    fn at(&self, index: usize) -> Ending {
        self.mixed
            .as_ref()
            .and_then(|v| v.get(index))
            .copied()
            .unwrap_or(self.first)
    }

    fn encoded_size(
        &self,
        len: usize,
        breaks: usize,
        bom: bool,
        limit: usize,
    ) -> Result<usize, SaveError> {
        let mapped = self
            .mixed
            .as_deref()
            .map_or(&[][..], |v| &v[..breaks.min(v.len())]);
        let mut extra = mapped.iter().filter(|&&e| e == Ending::CrLf).count();
        if self.first == Ending::CrLf {
            extra += breaks - mapped.len();
        }
        len.checked_add(if bom { 3 } else { 0 })
            .and_then(|size| size.checked_add(extra))
            .filter(|&size| size <= limit)
            .ok_or(SaveError::TooLarge)
    }

    pub(super) fn snapshot(
        &self,
        text: &str,
        breaks: usize,
        bom: bool,
        limit: usize,
    ) -> Result<String, SaveError> {
        let size = self.encoded_size(text.len(), breaks, bom, limit)?;
        let mut copy = String::new();
        copy.try_reserve_exact(size)
            .map_err(|_| SaveError::OutOfMemory)?;
        copy.push_str(text);
        Ok(copy)
    }

    pub(super) fn encode(
        &self,
        text: String,
        bom: bool,
        limit: usize,
    ) -> Result<Vec<u8>, SaveError> {
        let mut bytes = text.into_bytes();
        let len = bytes.len();
        let mut breaks = if self.mixed.is_some() || self.first == Ending::CrLf {
            bytes.iter().filter(|&&b| b == b'\n').count()
        } else {
            0
        };
        let size = self.encoded_size(len, breaks, bom, limit)?;
        bytes
            .try_reserve_exact(size - len)
            .map_err(|_| SaveError::OutOfMemory)?;
        bytes.resize(size, 0);

        // 越境しないよう末尾から展開する。改行以外の UTF-8 は連続したまま移す。
        let mut end = len;
        let mut dest = size;
        if self.first != Ending::Lf || self.mixed.is_some() {
            while let Some(i) = bytes[..end].iter().rposition(|&b| b == b'\n') {
                let ending = if self.mixed.is_some() {
                    breaks -= 1;
                    self.at(breaks)
                } else {
                    self.first
                };
                dest -= end - i - 1;
                bytes.copy_within(i + 1..end, dest);
                dest -= 1;
                bytes[dest] = if ending == Ending::Cr { b'\r' } else { b'\n' };
                if ending == Ending::CrLf {
                    dest -= 1;
                    bytes[dest] = b'\r';
                }
                end = i;
            }
        }
        if bom {
            bytes.copy_within(..end, 3);
            bytes[..3].copy_from_slice(b"\xef\xbb\xbf");
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_crlf_snapshot_needs_no_second_document_buffer() {
        let endings = LineEndings::detect("a\r\n").unwrap();
        let text = "123456789abcdef\n".repeat(65536);
        let size = text.len() + 65536 + 3;
        let snapshot = endings.snapshot(&text, 65536, true, size).unwrap();
        let address = snapshot.as_ptr();
        let encoded = endings.encode(snapshot, true, size).unwrap();
        assert_eq!(encoded.as_ptr(), address);
        assert_eq!(encoded.len(), size);
        assert_eq!(&encoded[..3], b"\xef\xbb\xbf");
        assert!(
            encoded[3..]
                .chunks(17)
                .all(|line| line == b"123456789abcdef\r\n")
        );
    }

    #[test]
    fn varied_endings_round_trip_in_the_snapshot_buffer() {
        for mut pattern in 0..3usize.pow(5) {
            let mut original = String::new();
            for part in ["日本語", "", "a", "", "📝"] {
                original.push_str(part);
                original.push_str(["\r", "\r\n", "\n"][pattern % 3]);
                pattern /= 3;
            }
            let endings = LineEndings::detect(&original).unwrap();
            let normalized = original.replace("\r\n", "\n").replace('\r', "\n");
            // Empty lines can join a CR and an LF into one on-disk break.
            let breaks = normalized.matches('\n').count();
            for bom in [true, false] {
                let expected = if bom {
                    format!("\u{feff}{original}")
                } else {
                    original.clone()
                };
                let size = expected.len();
                assert_eq!(
                    endings.snapshot(&normalized, breaks, bom, size - 1),
                    Err(SaveError::TooLarge)
                );
                let text = endings.snapshot(&normalized, breaks, bom, size).unwrap();
                let address = text.as_ptr();
                let encoded = endings.encode(text, bom, size).unwrap();
                assert_eq!(encoded, expected.as_bytes());
                assert_eq!(address, encoded.as_ptr());
            }
        }
    }
}
