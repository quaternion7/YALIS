//! The disposable chooser process owns its STA and both native dialogs.
use super::Choice;
use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, LPARAM, S_OK, WPARAM},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::{
            Controls::{
                TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_COMMAND_LINKS, TDM_ENABLE_BUTTON,
                TDN_CREATED, TaskDialogIndirect,
            },
            Shell::{
                FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog,
                SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{IDCANCEL, SendMessageW},
        },
    },
    core::{HRESULT, HSTRING, PCWSTR, w},
};
const PASTE_PATH: i32 = 100;
const SAVE_FILE: i32 = 101;

unsafe extern "system" fn disable_save(
    hwnd: HWND,
    message: TASKDIALOG_NOTIFICATIONS,
    _: WPARAM,
    _: LPARAM,
    _: isize,
) -> HRESULT {
    if message == TDN_CREATED {
        unsafe {
            SendMessageW(
                hwnd,
                TDM_ENABLE_BUTTON.0 as u32,
                Some(WPARAM(SAVE_FILE as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    S_OK
}

pub(super) fn choose() -> Result<Choice, Box<dyn std::error::Error>> {
    let name = std::env::var("YALIS_OFFER_NAME")?;
    let path = std::env::var("YALIS_OFFER_PATH")?;
    let size = std::env::var("YALIS_OFFER_SIZE")?.parse::<u64>()?;
    let allowed = size <= yalis_service::interactions::FILE_BYTES as u64;
    let limit = if allowed {
        ""
    } else {
        " · exceeds the 1 GiB transfer limit"
    };
    let content = HSTRING::from(format!("{path}\n{size} bytes{limit}"));
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: PASTE_PATH,
            pszButtonText: w!("Paste path\nInsert the path as text."),
        },
        TASKDIALOG_BUTTON {
            nButtonID: SAVE_FILE,
            pszButtonText: w!("Save file…\nChoose where to save a copy."),
        },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("YALIS · Peer clipboard"),
        pszMainInstruction: w!("Paste a path or save the file?"),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pfCallback: if allowed { None } else { Some(disable_save) },
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    let mut button = 0;
    // All borrowed UTF-16 strings and command links outlive the modal call.
    unsafe {
        TaskDialogIndirect(&config, Some(&mut button), None, None)?;
    }
    Ok(match button {
        PASTE_PATH => Choice::Path,
        SAVE_FILE if allowed => {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            }
            let result = save_as(&name);
            unsafe {
                CoUninitialize();
            }
            result?
        }
        _ => Choice::Cancel,
    })
}
fn save_as(name: &str) -> windows::core::Result<Choice> {
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
        dialog.SetTitle(w!("Save peer file"))?;
        dialog.SetFileName(&HSTRING::from(name))?;
        if let Err(e) = dialog.Show(None) {
            if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(Choice::Cancel);
            }
            return Err(e);
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let owned = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Ok(Choice::Save(PathBuf::from(owned)))
    }
}
