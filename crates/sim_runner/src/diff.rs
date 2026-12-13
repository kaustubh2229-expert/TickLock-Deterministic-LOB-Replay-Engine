use std::fs;
use std::path::Path;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ReplayRecord {
    pub timestamp_ns: u64,
    pub sequence_number: u64,
    pub state_hash: u64,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Divergence {
    pub record_index: usize,
    pub timestamp_ns: u64,
    pub sequence_number: u64,
    pub left_hash: u64,
    pub right_hash: u64,
}

pub fn diff_runs(left: &Path, right: &Path) -> std::io::Result<Option<Divergence>> {
    let a = fs::read(left)?;
    let b = fs::read(right)?;
    let records = a.len().max(b.len()).div_ceil(24);
    for index in 0..records {
        let read = |bytes: &[u8]| -> ReplayRecord {
            let start = index * 24;
            let field = |offset| {
                let mut x = [0u8; 8];
                if let Some(v) = bytes.get(offset..offset + 8) {
                    x.copy_from_slice(v);
                }
                u64::from_le_bytes(x)
            };
            ReplayRecord {
                timestamp_ns: field(start),
                sequence_number: field(start + 8),
                state_hash: field(start + 16),
            }
        };
        let l = read(&a);
        let r = read(&b);
        if l != r {
            return Ok(Some(Divergence {
                record_index: index,
                timestamp_ns: l.timestamp_ns.min(r.timestamp_ns),
                sequence_number: l.sequence_number.min(r.sequence_number),
                left_hash: l.state_hash,
                right_hash: r.state_hash,
            }));
        }
    }
    Ok(None)
}
