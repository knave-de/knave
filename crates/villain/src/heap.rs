//! Returns freed allocator memory to the system after large transient work.

/// glibc keeps freed heap and thread-arena pages resident; release them.
/// Walks every arena, so call it after rare bursts, not per frame.
pub(crate) fn trim() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim only releases free pages and is thread-safe.
    unsafe {
        libc::malloc_trim(0);
    }
}
