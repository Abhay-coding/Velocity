//! File Explorer starts this for one click on the menu and hands over the whole selection at once.
use std::{
    cell::RefCell,
    ffi::c_void,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::{
    core::{implement, IUnknown, Interface, GUID, PCWSTR},
    Win32::{
        Foundation::{BOOL, CLASS_E_NOAGGREGATION, E_FAIL, POINT},
        System::Com::{
            CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemFree, CoUninitialize, IClassFactory, IClassFactory_Impl,
            CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, REGCLS_SINGLEUSE,
        },
        UI::Shell::{
            IExecuteCommand, IExecuteCommand_Impl, IObjectWithSelection, IObjectWithSelection_Impl, IShellItemArray, SIGDN_FILESYSPATH,
        },
    },
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
};

use super::{Order, Verb};

type Slip = Rc<RefCell<Option<Order>>>;

#[implement(IClassFactory)]
struct Factory(Verb, Slip);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Option<&IUnknown>, wanted: *const GUID, object: *mut *mut c_void) -> windows::core::Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IUnknown = Command { verb: self.0, slip: self.1.clone(), selection: RefCell::default() }.into();
        unsafe { command.query(wanted, object) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[implement(IExecuteCommand, IObjectWithSelection)]
struct Command {
    verb: Verb,
    slip: Slip,
    selection: RefCell<Option<IShellItemArray>>,
}

impl IObjectWithSelection_Impl for Command_Impl {
    fn SetSelection(&self, items: Option<&IShellItemArray>) -> windows::core::Result<()> {
        *self.selection.borrow_mut() = items.cloned();
        Ok(())
    }

    fn GetSelection(&self, wanted: *const GUID, object: *mut *mut c_void) -> windows::core::Result<()> {
        match &*self.selection.borrow() {
            Some(items) => unsafe { items.query(wanted, object) }.ok(),
            None => Err(E_FAIL.into()),
        }
    }
}

impl IExecuteCommand_Impl for Command_Impl {
    fn SetKeyState(&self, _keys: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetParameters(&self, _text: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetPosition(&self, _place: &POINT) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetShowWindow(&self, _show: i32) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetNoShowUI(&self, _quiet: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetDirectory(&self, _folder: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    /// Only takes the names. File Explorer waits for the answer, so the work starts after it.
    fn Execute(&self) -> windows::core::Result<()> {
        let items = self.selection.borrow_mut().take().ok_or(E_FAIL)?;
        *self.slip.borrow_mut() = Some(Order { verb: self.verb, paths: paths(&items)? });
        Ok(())
    }
}

/// Things without a place on a drive, such as Control Panel items, are left out.
fn paths(items: &IShellItemArray) -> windows::core::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    unsafe {
        for index in 0..items.GetCount()? {
            let Ok(name) = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH) else { continue };
            paths.push(PathBuf::from(<std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(name.as_wide())));
            CoTaskMemFree(Some(name.0.cast()));
        }
    }
    Ok(paths)
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Waits for the click that started this process. None when it never arrives.
pub(super) fn wait() -> Result<Option<Order>> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    let slip = Slip::default();
    let mut classes = Vec::new();
    for verb in Verb::ALL {
        let factory: IClassFactory = Factory(verb, slip.clone()).into();
        let class = GUID::from(verb.class().trim_matches(['{', '}']));
        classes.push(unsafe { CoRegisterClassObject(&class, &factory, CLSCTX_LOCAL_SERVER, REGCLS_SINGLEUSE)? });
    }
    let limit = Instant::now() + Duration::from_secs(30);
    while slip.borrow().is_none() && Instant::now() < limit {
        pump(200);
    }
    for class in classes {
        let _ = unsafe { CoRevokeClassObject(class) };
    }
    // The answer to the last call and the goodbyes still have to go out.
    pump(20);
    let order = slip.borrow_mut().take();
    Ok(order)
}

fn pump(wait: u32) {
    unsafe {
        MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait, QS_ALLINPUT);
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
