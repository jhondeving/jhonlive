//! Safe access to the length of a PipeWire DMA-BUF.

use std::{
    fs::File,
    io::{self, Seek, SeekFrom},
    os::fd::BorrowedFd,
};

use gstreamer as gst;
use gstreamer_allocators::{DmaBufAllocator, DmaBufMemoryRef, prelude::DmaBufAllocatorExtManual};

pub fn sized_plane(
    allocator: &DmaBufAllocator,
    memory: &DmaBufMemoryRef,
    plane_bytes: usize,
) -> io::Result<Option<gst::Memory>> {
    let start = memory.offset();
    let end = start.checked_add(plane_bytes).filter(|_| plane_bytes > 0)
        .ok_or_else(|| io::Error::other("invalid DMA-BUF plane range"))?;
    // memory keeps the descriptor open; duplicate it so the replacement
    // allocator can own and close its descriptor independently.
    let fd = unsafe { BorrowedFd::borrow_raw(memory.fd()) };
    let mut file = File::from(fd.try_clone_to_owned()?);
    let size = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    if end as u64 > size {
        return Err(io::Error::other("DMA-BUF plane extends past the descriptor length"));
    }
    if memory.size() >= plane_bytes {
        return Ok(None);
    }
    // The kernel-reported length covers the entire allocation we expose.
    let replacement = unsafe { allocator.alloc_dmabuf(file, end) }.map_err(io::Error::other)?;
    Ok(Some(if start == 0 { replacement } else { replacement.share(start..end) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer_allocators::DmaBufMemory;
    use std::io::Write;

    #[test]
    fn reads_the_full_plane_and_rejects_truncated_backing() {
        gst::init().unwrap();
        let allocator = DmaBufAllocator::new();
        let mut file = tempfile::tempfile().unwrap();
        file.seek(SeekFrom::Start(8191)).unwrap();
        file.write_all(&[42]).unwrap();
        // The fixture owns its fd and the one-byte advertised range is valid.
        let short = unsafe { allocator.alloc_dmabuf(file, 1) }.unwrap();
        let short = short.downcast_memory_ref::<DmaBufMemory>().unwrap();
        assert!(sized_plane(&allocator, short, 8193).is_err());
        let prepared = sized_plane(&allocator, short, 8192).unwrap().unwrap();
        assert_eq!(prepared.map_readable().unwrap().as_slice()[8191], 42);
    }
}
