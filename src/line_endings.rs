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

impl LineEndings {
    pub(super) fn detect(text: &str) -> Self {
        if !text.contains('\r') {
            return Self::default();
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
                mixed.get_or_insert_with(|| vec![first; i]).push(end);
            }
        }
        Self {
            first,
            mixed: mixed.map(Arc::new),
        }
    }

    fn at(&self, index: usize) -> Ending {
        self.mixed
            .as_ref()
            .and_then(|v| v.get(index))
            .copied()
            .unwrap_or(self.first)
    }

    pub(super) fn encode(&self, text: String, bom: bool, limit: usize) -> Option<Vec<u8>> {
        let mut size = text.len() + if bom { 3 } else { 0 };
        if size > limit {
            return None;
        }
        if self.first == Ending::CrLf || self.mixed.is_some() {
            let breaks = text.bytes().filter(|&b| b == b'\n').count();
            size += if self.mixed.is_some() {
                (0..breaks).filter(|&i| self.at(i) == Ending::CrLf).count()
            } else {
                breaks
            };
            if size > limit {
                return None;
            }
        }
        if !bom && self.first == Ending::Lf && self.mixed.is_none() {
            return Some(text.into_bytes());
        }
        let mut bytes = Vec::with_capacity(size);
        if bom {
            bytes.extend_from_slice(b"\xef\xbb\xbf");
        }
        for (index, line) in text.split_inclusive('\n').enumerate() {
            let Some(body) = line.strip_suffix('\n') else {
                bytes.extend_from_slice(line.as_bytes());
                break;
            };
            bytes.extend_from_slice(body.as_bytes());
            // Keep mixed endings by break position. Additional breaks follow the first.
            bytes.extend_from_slice(match self.at(index) {
                Ending::Lf => b"\n",
                Ending::CrLf => b"\r\n",
                Ending::Cr => b"\r",
            });
        }
        Some(bytes)
    }
}
