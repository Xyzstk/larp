//! One verified zlib intermediate attached to the existing worker scratch.
//! No second buffer, global map, extra file handle, or cross-worker lookup.
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Descriptor {
    pub offset: u64,
    pub source: u32,
    pub intermediate: u32,
    pub destination: u32,
    pub options: u64,
}

#[derive(Debug)]
pub(super) struct Stamp {
    generation: Weak<()>,
    descriptor: Descriptor,
    pub written: usize,
}

impl Stamp {
    pub fn new(generation: &Arc<()>, descriptor: Descriptor, written: usize) -> Option<Self> {
        (written != 0 && written <= descriptor.intermediate as usize).then(|| Self {
            generation: Arc::downgrade(generation),
            descriptor,
            written,
        })
    }

    fn matches(&self, generation: &Arc<()>, descriptor: Descriptor) -> bool {
        // The weak allocation keeps the old identity address from being
        // reused even after the corresponding file has closed. No file
        // object/handle is retained and no strong reference is acquired.
        self.generation.as_ptr() == Arc::as_ptr(generation) && self.descriptor == descriptor
    }
}

pub(super) struct PackedScratch {
    buffer: Vec<u8>,
    stamp: Option<Stamp>,
}

impl PackedScratch {
    pub const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            stamp: None,
        }
    }

    pub fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    pub fn take_hit(
        &mut self,
        generation: &Arc<()>,
        descriptor: Descriptor,
    ) -> Option<(Vec<u8>, Stamp)> {
        let stamp = self.stamp.as_ref()?;
        if !stamp.matches(generation, descriptor) || stamp.written > self.buffer.len() {
            return None;
        }
        let stamp = self.stamp.take().expect("checked above");
        Some((std::mem::take(&mut self.buffer), stamp))
    }

    /// Any ordinary mutable access (resize, trim, allocate) invalidates proof.
    pub fn with_mut<R>(&mut self, f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
        self.stamp = None;
        f(&mut self.buffer)
    }

    /// Preserve the original TLS larger-buffer-wins policy, together with the
    /// proof belonging to that exact allocation; a losing return cannot
    /// overwrite the winner's stamp.
    pub fn give(&mut self, buffer: Vec<u8>, stamp: Option<Stamp>, cap: usize) {
        if buffer.capacity() <= cap
            && !buffer.is_empty()
            && buffer.capacity() > self.buffer.capacity()
        {
            self.stamp = stamp.filter(|stamp| stamp.written <= buffer.len());
            self.buffer = buffer;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CAP: usize = 4 << 20;
    fn descriptor() -> Descriptor {
        Descriptor {
            offset: 64,
            source: 11,
            intermediate: 256,
            destination: 1024,
            options: 3,
        }
    }

    fn stamp(g: &Arc<()>, d: Descriptor, n: usize) -> Option<Stamp> {
        Stamp::new(g, d, n)
    }

    #[test]
    fn exact_intermediate_and_no_strong_file_reference() {
        let g = Arc::new(());
        let d = descriptor();
        let mut slot = PackedScratch::new();
        let mut bytes = vec![0x37; 256];
        bytes[127] = 0xfe;
        let ptr = bytes.as_ptr();
        slot.give(bytes, stamp(&g, d, 128), CAP);
        assert_eq!(Arc::strong_count(&g), 1);
        let (buffer, mark) = slot.take_hit(&g, d).unwrap();
        assert_eq!(buffer.as_ptr(), ptr);
        assert_eq!(mark.written, 128);
        assert_eq!(buffer[127], 0xfe);
        assert!(slot.take_hit(&g, d).is_none());
        slot.give(buffer, Some(mark), CAP);
        assert!(slot.take_hit(&g, d).is_some());
    }

    #[test]
    fn every_descriptor_field_and_reopened_generation_must_match() {
        let g = Arc::new(());
        let d = descriptor();
        let mut slot = PackedScratch::new();
        slot.give(vec![1; 256], stamp(&g, d, 256), CAP);
        for other in [
            Descriptor { offset: 65, ..d },
            Descriptor { source: 12, ..d },
            Descriptor {
                intermediate: 255,
                ..d
            },
            Descriptor {
                destination: 1025,
                ..d
            },
            Descriptor { options: 7, ..d },
        ] {
            assert!(slot.take_hit(&g, other).is_none());
        }
        drop(g);
        let reopened = Arc::new(());
        assert!(slot.take_hit(&reopened, d).is_none());
    }

    #[test]
    fn mutating_trim_or_generic_take_never_leaves_a_stamp() {
        let g = Arc::new(());
        let d = descriptor();
        let mut slot = PackedScratch::new();
        slot.give(vec![1; 256], stamp(&g, d, 256), CAP);
        slot.with_mut(|buf| buf[0] = 0);
        assert!(slot.take_hit(&g, d).is_none());
        let buf = slot.with_mut(std::mem::take);
        slot.give(buf, stamp(&g, d, 256), CAP);
        slot.with_mut(|buf| *buf = Vec::new());
        assert!(slot.take_hit(&g, d).is_none());
    }

    #[test]
    fn larger_return_wins_with_its_own_stamp_and_outliers_are_not_retained() {
        let g = Arc::new(());
        let d = descriptor();
        let mut slot = PackedScratch::new();
        slot.give(vec![7; 512], stamp(&g, d, 128), CAP);
        slot.give(vec![8; 256], stamp(&g, d, 256), CAP);
        let (buf, mark) = slot.take_hit(&g, d).unwrap();
        assert_eq!(buf[0], 7);
        assert_eq!(mark.written, 128);
        slot.give(buf, None, CAP);
        assert!(slot.take_hit(&g, d).is_none());
        slot.give(vec![0; CAP + 1], stamp(&g, d, 128), CAP);
        assert_eq!(slot.capacity(), 512);
    }

    #[test]
    fn empty_or_out_of_bounds_proof_is_not_valid() {
        let g = Arc::new(());
        let d = descriptor();
        assert!(stamp(&g, d, 0).is_none());
        assert!(stamp(&g, d, 257).is_none());
        let mut slot = PackedScratch::new();
        slot.give(vec![1; 8], stamp(&g, d, 16), CAP);
        assert!(slot.take_hit(&g, d).is_none());
    }
}
