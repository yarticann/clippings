//! Outbound Windows file drag. The data object owns a Unicode CF_HDROP.
use std::mem::{ManuallyDrop, size_of};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT_COPY, IDropSource, OleInitialize, OleUninitialize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, VK_LBUTTON,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DROPFILES, ILClone, ILFindLastID, ILFree, ILRemoveLastID, SHCreateDataObject, SHDoDragDrop,
    SHParseDisplayName,
};
use windows::core::{BOOL, PCWSTR};

pub fn payload_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_file()
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err("Clip is missing or unavailable.".into());
    }
    std::path::absolute(path).map_err(|e| format!("Invalid clip path: {e}"))
}

struct OleGuard;
impl OleGuard {
    fn initialize() -> Result<Self, String> {
        unsafe { OleInitialize(None) }
            .map_err(|e| format!("Initialize Windows drag and drop: {e}"))?;
        Ok(Self)
    }
}
impl Drop for OleGuard {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}
struct ItemId(*mut ITEMIDLIST);
impl Drop for ItemId {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

fn file_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Ownership transfers to the data object only after SetData succeeds.
unsafe fn set_file_drop(object: &IDataObject, path: &Path) -> Result<(), String> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let bytes = size_of::<DROPFILES>() + name.len() * size_of::<u16>();
    let global: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }
        .map_err(|e| format!("Allocate file drag data: {e}"))?;
    let ptr = unsafe { GlobalLock(global) } as *mut u8;
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(global)) };
        return Err("Lock file drag data failed.".into());
    }
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: BOOL(1),
        ..Default::default()
    };
    unsafe {
        std::ptr::write_unaligned(ptr.cast::<DROPFILES>(), header);
        std::ptr::copy_nonoverlapping(
            name.as_ptr().cast::<u8>(),
            ptr.add(size_of::<DROPFILES>()),
            name.len() * 2,
        );
        let _ = GlobalUnlock(global);
    }
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: global },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    if let Err(error) = unsafe { object.SetData(&file_format(), &medium, true) } {
        let _ = unsafe { GlobalFree(Some(global)) };
        return Err(format!("Set CF_HDROP file data: {error}"));
    }
    Ok(())
}

unsafe fn file_object(path: &Path) -> Result<IDataObject, String> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut id = std::ptr::null_mut();
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut id, 0, None) }
        .map_err(|e| format!("Resolve clip for drag: {e}"))?;
    let id = ItemId(id);
    // Shell data objects require a parent PIDL and a child relative to that parent.
    let parent = ItemId(unsafe { ILClone(id.0) });
    if parent.0.is_null() || !unsafe { ILRemoveLastID(Some(parent.0)) }.as_bool() {
        return Err("Could not resolve clip parent for drag.".into());
    }
    let child = unsafe { ILFindLastID(id.0) } as *const ITEMIDLIST;
    let object: IDataObject =
        unsafe { SHCreateDataObject(Some(parent.0), Some(&[child]), None::<&IDataObject>) }
            .map_err(|e| format!("Create file drag payload: {e}"))?;
    unsafe { set_file_drop(&object, path) }?;
    Ok(object)
}

pub fn drag(path: &Path) -> Result<(), String> {
    let path = payload_path(path)?;
    // GPUI captures the mouse on button-down. OLE must own capture during
    // its modal drag loop so other applications receive drag-enter events.
    if unsafe { GetKeyState(VK_LBUTTON.0 as i32) } >= 0 {
        return Ok(());
    }
    let _ole = OleGuard::initialize()?;
    let object = unsafe { file_object(&path) }?;
    if !unsafe { GetCapture() }.is_invalid() {
        unsafe { ReleaseCapture() }.map_err(|e| format!("Release mouse capture for drag: {e}"))?;
    }
    // SHDoDragDrop supplies the standard shell IDropSource when none is provided.
    // Keep both the data object and OLE apartment alive through the modal drag loop.
    unsafe { SHDoDragDrop(None, &object, None::<&IDropSource>, DROPEFFECT_COPY) }
        .map_err(|e| format!("File drag failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::ReleaseStgMedium;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    #[test]
    fn unicode_file_drop_round_trips_actual_path() {
        let dir = std::env::temp_dir().join(format!("clippings-drag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip — 日本語.mp4");
        std::fs::write(&path, b"test").unwrap();
        let path = payload_path(&path).unwrap();
        {
            let _ole = OleGuard::initialize().unwrap();
            let object = unsafe { file_object(&path) }.unwrap();
            let mut medium = unsafe { object.GetData(&file_format()) }.unwrap();
            assert_eq!(medium.tymed, TYMED_HGLOBAL.0 as u32);
            let drop = HDROP(unsafe { medium.u.hGlobal }.0);
            let len = unsafe { DragQueryFileW(drop, 0, None) };
            let mut wide = vec![0u16; len as usize + 1];
            unsafe { DragQueryFileW(drop, 0, Some(&mut wide)) };
            assert_eq!(
                PathBuf::from(String::from_utf16(&wide[..len as usize]).unwrap()),
                path
            );
            assert_eq!(unsafe { DragQueryFileW(drop, u32::MAX, None) }, 1);
            unsafe { ReleaseStgMedium(&mut medium) };
        }
        assert!(payload_path(&dir.join("missing.mp4")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
