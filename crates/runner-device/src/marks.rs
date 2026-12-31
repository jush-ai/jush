//! An early veto on reopening a changed file, not a content proof.
//! Take identity and change times from the handle, not the path. The
//! stamp travels outside the device; don't disclose inode or volume IDs.
//! A new session in the same process must reject an old page's receipt
//! even if it still sees the same file.

use std::{fs::File, io};

use jush_shared_types::BlobRef;

#[cfg(unix)]
pub(super) fn stamp(file: &File, session: u64) -> io::Result<BlobRef> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    let value = format!("{session}:{}:{}:{}:{}:{}:{}:{}:{}", crate::numbers::epoch(), info.dev(),
        info.ino(), info.size(), info.ctime(), info.ctime_nsec(), info.mtime(), info.mtime_nsec());
    Ok(BlobRef::of(value.as_bytes()))
}

#[cfg(windows)]
pub(super) fn stamp(file: &File, session: u64) -> io::Result<BlobRef> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_ID_INFO, FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut id = FILE_ID_INFO::default();
    let mut info = FILE_BASIC_INFO::default();
    // Both buffers have exactly the type and size required by their info
    // classes and the borrowed file owns the handle through both calls.
    unsafe {
        if GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo,
            (&raw mut id).cast(), size_of::<FILE_ID_INFO>() as u32) == 0
            || GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo,
                (&raw mut info).cast(), size_of::<FILE_BASIC_INFO>() as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let value = format!("{session}:{}:{}:{:?}:{}:{}:{}", crate::numbers::epoch(), id.VolumeSerialNumber,
        id.FileId.Identifier, file.metadata()?.len(), info.ChangeTime, info.LastWriteTime);
    Ok(BlobRef::of(value.as_bytes()))
}
