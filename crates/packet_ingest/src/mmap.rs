use crate::IngestError;
use core::ptr::NonNull;
use std::fs::File;
use std::path::Path;

/// Read-only memory-mapped capture file (`Send + Sync`).
/// Zero heap allocations occur when slicing packet payloads after `open`.
pub struct MmapCapture {
    #[cfg(unix)]
    base: NonNull<u8>,
    #[cfg(unix)]
    len: usize,
    #[cfg(not(unix))]
    buf: Box<[u8]>,
}

// SAFETY: The mapped region is strictly read-only (`PROT_READ`) and immutable for the lifetime of `MmapCapture`. unsafe impl Send for MmapCapture {} unsafe impl Sync for MmapCapture {}

impl MmapCapture {
    /// Opens and memory-maps a PCAP/PCAPNG file during `SimPhase::Init`.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, IngestError>
{
         let file = File::open(path).map_err(|e|
IngestError::IoError(e.raw_os_error().unwrap_or(-1)))?;
         Self::from_file(&file)
    }

    #[cfg(unix)]
    pub fn from_file(file: &File) -> Result<Self, IngestError> {
         use std::os::unix::io::AsRawFd;

         let metadata = file
             .metadata()
             .map_err(|e|
IngestError::IoError(e.raw_os_error().unwrap_or(-1)))?;
         let len_u64 = metadata.len();
         if len_u64 == 0 {
             return Err(IngestError::EmptyFile);
         }
         let len = usize::try_from(len_u64).map_err(|_|
IngestError::FileTooLarge)?;

         // SAFETY: Valid file descriptor, non-zero length, read-only private mapping.
         let ptr = unsafe {
             libc::mmap(
                 core::ptr::null_mut(),
                 len,
                 libc::PROT_READ,
                 libc::MAP_PRIVATE,
                 file.as_raw_fd(),
                 0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err =
std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(IngestError::MmapFailed(err));
        }

        // Hint sequential read-ahead to the kernel page cache.
        // SAFETY: `ptr` is a valid mapping of `len` bytes.
        unsafe {
            let _ = libc::madvise(ptr, len, libc::MADV_SEQUENTIAL);
        }

        let base =
NonNull::new(ptr.cast::<u8>()).ok_or(IngestError::MmapFailed(-1))?;
        Ok(Self { base, len })
    }

    #[cfg(not(unix))]
    pub fn from_file(file: &File) -> Result<Self, IngestError> {
        use std::io::Read;

        let metadata = file
            .metadata()
            .map_err(|e|
IngestError::IoError(e.raw_os_error().unwrap_or(-1)))?;
        if metadata.len() == 0 {
            return Err(IngestError::EmptyFile);
        }
        let mut raw = Vec::with_capacity(metadata.len() as usize);
        let mut reader = file;
        reader
            .read_to_end(&mut raw)
            .map_err(|e|
IngestError::IoError(e.raw_os_error().unwrap_or(-1)))?;
        Ok(Self {
            buf: raw.into_boxed_slice(),
        })
    }

    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        #[cfg(unix)]
        {
             // SAFETY: `self.base` is valid and immutable for `self.len` bytes until `Drop`.
             unsafe { core::slice::from_raw_parts(self.base.as_ptr(),
self.len) }
        }
        #[cfg(not(unix))]
        {
             &self.buf
        }
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Zero-copy slice lookup for a framed `PacketDescriptor`.
    #[inline]
    #[must_use]
    pub fn slice(&self, offset: u64, len: u32) -> Option<&[u8]> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len as usize)?;
        self.as_bytes().get(start..end)
    }
}

#[cfg(unix)]
impl Drop for MmapCapture {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.len` were returned by `libc::mmap` in `from_file`.
        unsafe {
             let _ = libc::munmap(self.base.as_ptr().cast(), self.len);
        }
    }
}
