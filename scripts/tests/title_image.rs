use std::ops::Range;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

pub(super) struct TitleImage {
    base: *mut u8,
    range: Range<usize>,
}

impl TitleImage {
    pub(super) fn new(range: Range<usize>) -> Self {
        assert!(!range.is_empty() && range.end <= isize::MAX as usize);
        let base = unsafe { VirtualAlloc(std::ptr::null(), range.end, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(
            !base.is_null(),
            "reserve failed: {}",
            std::io::Error::last_os_error()
        );
        let image = Self {
            base: base.cast(),
            range,
        };
        let start = image.base.wrapping_add(image.range.start);
        let committed =
            unsafe { VirtualAlloc(start.cast(), image.range.len(), MEM_COMMIT, PAGE_READWRITE) };
        assert!(
            !committed.is_null(),
            "commit failed: {}",
            std::io::Error::last_os_error()
        );
        image
    }

    pub(super) fn base(&self) -> usize {
        self.base as usize
    }

    pub(super) fn bytes_mut(&mut self) -> &mut [u8] {
        let start = self.base.wrapping_add(self.range.start);
        unsafe { std::slice::from_raw_parts_mut(start, self.range.len()) }
    }
}

impl Drop for TitleImage {
    fn drop(&mut self) {
        let released = unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
        if released == 0 {
            let error = std::io::Error::last_os_error();
            if std::thread::panicking() {
                tracing::error!(%error, "test image release failed while unwinding");
            } else {
                panic!("test image release failed: {error}");
            }
        }
    }
}
