//! Moves files to the Recycle Bin. This is the only place where data of an agent is removed.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{self, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{io, ptr, thread};

/// What it is called.
pub const NAME: &str = "Recycle Bin";

/// Moves files and folders to the Recycle Bin, or nothing if the first one cannot be moved.
/// What has no place there stays where it is. An error is a message for you.
pub fn recycle(files: &[PathBuf]) -> Result<(), String> {
    let count = || files.iter().filter(|file| file.exists()).count();
    let before = count();
    // The shell wants a thread that has not been used for anything else.
    let work = || thread::scope(|scope| scope.spawn(|| move_all(files)).join());
    let result = work().expect("the thread of the Recycle Bin");
    // What has really happened is more important than what the shell says.
    let left = count();
    if left == 0 && before > 0 {
        return Ok(());
    }
    let reason = result.err();
    let reason = reason.unwrap_or_else(|| "Windows does not say why".to_owned());
    Err(match left == before {
        true => format!("Nothing is deleted: {reason}"),
        false => format!("Only a part is in the Recycle Bin: {reason}"),
    })
}

type Object = *mut c_void;
type Result32 = i32;

const E_ABORT: Result32 = 0x8000_4004_u32 as i32;
const E_NOINTERFACE: Result32 = 0x8000_4002_u32 as i32;

fn check(result: Result32) -> Result<(), String> {
    // Access is denied or the file is open, here or in a folder that is to be moved.
    const COPYENGINE_E_IN_USE: [u32; 3] = [0x8027_0021, 0x8027_0027, 0x8027_0028];
    match result {
        0.. => Ok(()),
        _ if COPYENGINE_E_IN_USE.contains(&(result as u32)) => {
            Err("a file is in use or cannot be changed".to_owned())
        }
        // The usual errors of Windows are packed into such a number.
        _ if (result as u32) >> 16 == 0x8007 => {
            Err(io::Error::from_raw_os_error(result & 0xffff).to_string())
        }
        _ => Err(format!("error {result:#x} of Windows")),
    }
}

/// <https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-ifileoperation>
fn move_all(files: &[PathBuf]) -> Result<(), String> {
    const COINIT_APARTMENTTHREADED: u32 = 2;
    const CLSCTX_INPROC_SERVER: u32 = 1;
    // No windows and no questions.
    const FOF_NO_UI: u32 = 0x0614;
    const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
    // After an error the rest is left alone.
    const FOFX_EARLYFAILURE: u32 = 0x0010_0000;
    // It can be undone in Explorer.
    const FOFX_ADDUNDORECORD: u32 = 0x2000_0000;

    let sink = Sink {
        table: &SINK,
        no_place: AtomicBool::new(false),
    };
    // SAFETY: the functions get what their documentation wants: texts end with a zero, the
    // pointers are valid during the calls. `Owned` releases each object once, before `_shell` is
    // gone, and the sink lives longer than the operation that uses it.
    unsafe {
        check(CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED))?;
        let _shell = Shell;
        let mut operation = Owned(ptr::null_mut());
        check(CoCreateInstance(
            &FILE_OPERATION,
            ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &I_FILE_OPERATION,
            &mut operation.0,
        ))?;
        let table = &**operation.0.cast::<*const OperationTable>();
        let flags = FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE | FOFX_ADDUNDORECORD;
        check((table.set_flags)(operation.0, flags))?;
        check((table.advise)(operation.0, &sink, &mut 0))?;
        for file in files {
            // The shell does not understand `/`.
            let file = path::absolute(file).map_err(|e| e.to_string())?;
            let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
            let mut item = Owned(ptr::null_mut());
            let made = SHCreateItemFromParsingName(
                name.as_ptr(),
                ptr::null_mut(),
                &I_SHELL_ITEM,
                &mut item.0,
            );
            check(made)?;
            check((table.delete)(operation.0, item.0, ptr::null_mut()))?;
        }
        let done = (table.perform)(operation.0);
        if sink.no_place.load(Ordering::Relaxed) {
            return Err(
                "this drive has no Recycle Bin, or the files are too large for it".to_owned(),
            );
        }
        check(done)?;
        let mut is_aborted = 0;
        check((table.is_aborted)(operation.0, &mut is_aborted))?;
        match is_aborted {
            0 => Ok(()),
            _ => Err("Windows has stopped halfway".to_owned()),
        }
    }
}

/// Undoes `CoInitializeEx`.
struct Shell;

impl Drop for Shell {
    fn drop(&mut self) {
        // SAFETY: it exists only after a successful `CoInitializeEx` in the same thread.
        unsafe { CoUninitialize() };
    }
}

/// An object of Windows or null.
struct Owned(Object);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every object begins with a pointer to a table of functions, and in every
            // table the third one releases the object.
            unsafe { ((**self.0.cast::<*const ObjectTable>()).release)(self.0) };
        }
    }
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
    fn is(&self, other: &Self) -> bool {
        (self.0, self.1, self.2, self.3) == (other.0, other.1, other.2, other.3)
    }
}

#[rustfmt::skip]
const FILE_OPERATION: Guid =
    Guid(0x3ad0_5575, 0x8857, 0x4850, [0x92, 0x77, 0x11, 0xb8, 0x5b, 0xdb, 0x8e, 0x09]);
#[rustfmt::skip]
const I_FILE_OPERATION: Guid =
    Guid(0x947a_ab5f, 0x0a5c, 0x4c13, [0xb4, 0xd6, 0x4b, 0xf7, 0x83, 0x6f, 0xc9, 0xf8]);
#[rustfmt::skip]
const I_SHELL_ITEM: Guid =
    Guid(0x4382_6d1e, 0xe718, 0x42ee, [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe]);
#[rustfmt::skip]
const I_SINK: Guid =
    Guid(0x04b0_f1a7, 0x9490, 0x44bc, [0x96, 0xe1, 0x42, 0x96, 0xa3, 0x12, 0x52, 0xe2]);
const I_UNKNOWN: Guid = Guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

#[repr(C)]
struct ObjectTable {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(Object) -> u32,
}

/// `IFileOperation`, the functions that are not used here are only counted.
#[repr(C)]
struct OperationTable {
    _object: ObjectTable,
    advise: unsafe extern "system" fn(Object, *const Sink, *mut u32) -> Result32,
    _unadvise: usize,
    set_flags: unsafe extern "system" fn(Object, u32) -> Result32,
    _from_message_to_copy: [usize; 12],
    delete: unsafe extern "system" fn(Object, Object, Object) -> Result32,
    _delete_many_and_new: [usize; 2],
    perform: unsafe extern "system" fn(Object) -> Result32,
    is_aborted: unsafe extern "system" fn(Object, *mut i32) -> Result32,
}

/// Windows deletes for good what does not fit into the Recycle Bin. But it says so to an
/// `IFileOperationProgressSink` before, and that one can refuse.
#[repr(C)]
struct Sink {
    table: *const SinkTable,
    no_place: AtomicBool,
}

type Ignored = extern "system" fn() -> Result32;

#[repr(C)]
struct SinkTable {
    query: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> Result32,
    add_ref: extern "system" fn() -> u32,
    release: extern "system" fn() -> u32,
    from_start_to_copy: [Ignored; 8],
    before_delete: unsafe extern "system" fn(*const Sink, u32, Object) -> Result32,
    from_deleted_to_timer: [Ignored; 7],
}

static SINK: SinkTable = SinkTable {
    query: sink_query,
    // It belongs to `move_all`, so nobody has to count who uses it.
    add_ref: sink_count,
    release: sink_count,
    from_start_to_copy: [sink_ignore; 8],
    before_delete: sink_before_delete,
    from_deleted_to_timer: [sink_ignore; 7],
};

unsafe extern "system" fn sink_query(
    sink: Object,
    wanted: *const Guid,
    found: *mut Object,
) -> Result32 {
    // SAFETY: Windows passes valid pointers.
    unsafe {
        let is_known = (*wanted).is(&I_UNKNOWN) || (*wanted).is(&I_SINK);
        *found = if is_known { sink } else { ptr::null_mut() };
        if is_known { 0 } else { E_NOINTERFACE }
    }
}

extern "system" fn sink_count() -> u32 {
    1
}

/// On x86-64 a function may ignore its arguments: the caller takes care of them.
extern "system" fn sink_ignore() -> Result32 {
    0
}

unsafe extern "system" fn sink_before_delete(
    sink: *const Sink,
    flags: u32,
    _item: Object,
) -> Result32 {
    const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;
    if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE != 0 {
        return 0;
    }
    // SAFETY: it is the sink that `move_all` has given.
    unsafe { (*sink).no_place.store(true, Ordering::Relaxed) };
    E_ABORT
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Object, mode: u32) -> Result32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: Object,
        context: u32,
        interface: *const Guid,
        object: *mut Object,
    ) -> Result32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHCreateItemFromParsingName(
        name: *const u16,
        context: Object,
        interface: *const Guid,
        object: *mut Object,
    ) -> Result32;
}

/// Nothing gets into your Recycle Bin here, so these are only the cases in which nothing is moved.
#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;
    use crate::sources::TempDir;

    #[test]
    fn a_missing_file_stops_everything() {
        let dir = TempDir::new("trash-missing");
        let file = dir.0.join("file");
        fs::write(&file, "text").unwrap();
        let error = recycle(&[file.clone(), dir.0.join("missing")]).unwrap_err();
        assert!(error.starts_with("Nothing is deleted: "), "{error}");
        assert_eq!(fs::read_to_string(file).unwrap(), "text");
    }

    #[test]
    fn a_file_in_use_stops_everything() {
        let dir = TempDir::new("trash-in-use");
        let [log, other] = ["log", "other"].map(|name| dir.0.join(name));
        fs::write(&log, "text").unwrap();
        fs::write(&other, "text").unwrap();
        // Nobody else may move it. A folder with such a file stays whole.
        let in_use = OpenOptions::new().read(true).share_mode(1).open(&log);
        for files in [vec![log.clone(), other.clone()], vec![dir.0.clone()]] {
            let error = recycle(&files).unwrap_err();
            let reason = "Nothing is deleted: a file is in use or cannot be changed";
            assert_eq!(error, reason);
        }
        drop(in_use);
        assert!(log.exists() && other.exists());
    }
}
