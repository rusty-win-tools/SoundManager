// Keep the original mixer, including its session identity and undo checks, independent of the UI.
#[path = r"..\..\..\src"]
mod original {
    pub mod mix;
}
pub use original::mix;

pub mod audio {
    use crate as pulse_ui;
    include!(r"..\..\..\src\audio.rs");
}

mod native {
    use std::path::PathBuf;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };

    pub fn executable(pid: u32) -> Option<PathBuf> {
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
            CloseHandle(process);
            (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&path[..len as usize])))
        }
    }
}
