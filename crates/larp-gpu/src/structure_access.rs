//! Cross-queue acceleration structure read/write hazard tracking
//! (`LARP_RT_QUEUE_ORDER`, default ON).
//!
//! Tracks merged byte intervals of acceleration structures read, written, or
//! transitively referenced (TLAS -> BLAS) by each command list so submissions
//! across direct and compute queues can detect overlapping RTAS hazards.

use std::sync::{Arc, OnceLock};

pub(crate) type Underlying = Arc<[(usize, usize)]>;

#[allow(dead_code)]
pub(crate) fn ordered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on_default_true("LARP_RT_QUEUE_ORDER"))
}

fn span((at, len): (u64, u64)) -> (usize, usize) {
    (at as usize, at.saturating_add(len) as usize)
}

fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|&(from, to)| from < to);
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        if let Some(last) = out.last_mut()
            && from <= last.1
        {
            last.1 = last.1.max(to);
        } else {
            out.push((from, to));
        }
    }
    out
}

fn touches(sorted: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to || sorted.is_empty() {
        return false;
    }
    let idx = sorted.partition_point(|&(_, end)| end <= from);
    sorted.get(idx).is_some_and(|&(start, _)| start < to)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn underlying(bytes: impl IntoIterator<Item = (u64, u64)>) -> Underlying {
    joined(
        bytes
            .into_iter()
            .filter(|&(_, len)| len > 0)
            .map(span)
            .collect(),
    )
    .into()
}

#[derive(Default)]
pub(crate) struct StructureAccess {
    reads: Vec<(usize, usize)>,
    writes: Vec<(usize, usize)>,
    under: Vec<Underlying>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl StructureAccess {
    pub(crate) fn read(&mut self, at: u64, len: u64) {
        let r = span((at, len));
        if len > 0 && !self.reads.contains(&r) {
            self.reads.push(r);
        }
    }

    pub(crate) fn write(&mut self, at: u64, len: u64) {
        if len > 0 {
            self.writes.push(span((at, len)));
        }
    }

    pub(crate) fn reach(&mut self, under: &Underlying) {
        if !under.is_empty() && !self.under.iter().any(|u| Arc::ptr_eq(u, under)) {
            self.under.push(under.clone());
        }
    }

    #[allow(dead_code)]
    pub(crate) fn clear(&mut self) {
        self.reads.clear();
        self.writes.clear();
        self.under.clear();
    }
}

#[derive(Default)]
pub(crate) struct StructureBytes {
    reads: Vec<(usize, usize)>,
    writes: Vec<(usize, usize)>,
    under: Vec<Underlying>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl StructureBytes {
    pub(crate) fn of<A: std::ops::Deref<Target = StructureAccess>>(
        lists: impl IntoIterator<Item = A>,
    ) -> StructureBytes {
        let mut bytes = StructureBytes::default();
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for list in lists {
            reads.extend_from_slice(&list.reads);
            writes.extend_from_slice(&list.writes);
            for under in &list.under {
                if !bytes.under.iter().any(|u| Arc::ptr_eq(u, under)) {
                    bytes.under.push(under.clone());
                }
            }
        }
        bytes.reads = joined(reads);
        bytes.writes = joined(writes);
        bytes
    }

    pub(crate) fn meet(&self, other: &StructureBytes) -> bool {
        self.writes_into(other) || other.writes_into(self)
    }

    fn writes_into(&self, other: &StructureBytes) -> bool {
        self.writes.iter().any(|&(from, to)| {
            touches(&other.reads, from, to)
                || touches(&other.writes, from, to)
                || other.under.iter().any(|u| touches(u, from, to))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hazard_detects_direct_and_transitive_tlas_blas_overlap() {
        let blas_under = underlying([(0x1000, 0x400), (0x2000, 0x400)]);
        let mut tracer = StructureAccess::default();
        tracer.read(0x8000, 0x200);
        tracer.reach(&blas_under);

        let mut builder = StructureAccess::default();
        builder.write(0x2200, 0x100);

        let mut disjoint = StructureAccess::default();
        disjoint.write(0x5000, 0x100);

        let b_trace = StructureBytes::of([&tracer]);
        let b_build = StructureBytes::of([&builder]);
        let b_other = StructureBytes::of([&disjoint]);

        assert!(b_trace.meet(&b_build), "BLAS write overlaps TLAS transitive read");
        assert!(b_build.meet(&b_trace));
        assert!(!b_trace.meet(&b_other), "disjoint range has no hazard");
        assert!(!b_trace.meet(&b_trace), "read-read has no hazard");
    }
}
