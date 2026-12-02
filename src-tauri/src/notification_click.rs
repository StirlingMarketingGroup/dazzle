//! A click on a Dazzle notification opens the window: while the notification
//! is on screen, and later in the Windows notification center.
//!
//! Windows calls a COM class that the app registered for its app ID. Two
//! values in the user's registry name it: `CustomActivator` under the app ID,
//! and `LocalServer32` under the class, the command Windows runs when no
//! Dazzle is running. A Dazzle started that way registers the class too, so it
//! gets the click and opens its window.

use std::ffi::c_void;
use windows::core::{implement, IUnknown, Interface, Ref, BOOL, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::CLASS_E_NOAGGREGATION;
use windows::Win32::System::Com::{
    CoRegisterClassObject, IClassFactory, IClassFactory_Impl, CLSCTX_LOCAL_SERVER,
    REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};

/// Dazzle's class for notification clicks.
const CLASS_ID: GUID = GUID::from_u128(0x8f2c1b7e_5d4a_4e36_9a71_3c0d6b5e2f48);

#[implement(INotificationActivationCallback)]
struct Click(tauri::AppHandle);

impl INotificationActivationCallback_Impl for Click_Impl {
    fn Activate(
        &self,
        _app_id: &PCWSTR,
        _arguments: &PCWSTR,
        _data: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        crate::show_window(&self.0);
        Ok(())
    }
}

#[implement(IClassFactory)]
struct ClickFactory(tauri::AppHandle);

impl IClassFactory_Impl for ClickFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        interface_id: *const GUID,
        object: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if outer.as_ref().is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let click: INotificationActivationCallback = Click(self.0.clone()).into();
        unsafe { click.query(interface_id, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Make this Dazzle the one Windows calls for a click on a Dazzle notification.
/// Call it on the main thread: Windows delivers the click on the thread that registered.
pub fn register(app: &tauri::AppHandle) -> Result<(), String> {
    // A dev build shows its notifications under PowerShell's app ID, so the
    // registry keeps naming the installed program.
    if tauri::is_dev() {
        return Ok(());
    }

    let class_id = format!("{{{CLASS_ID:?}}}");
    let exe = std::env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
    set_registry_text(
        &format!(
            r"Software\Classes\AppUserModelId\{}",
            app.config().identifier
        ),
        "CustomActivator",
        &class_id,
    )?;
    set_registry_text(
        &format!(r"Software\Classes\CLSID\{class_id}\LocalServer32"),
        "",
        &format!("\"{}\"", exe.display()),
    )?;

    let factory: IClassFactory = ClickFactory(app.clone()).into();
    unsafe {
        CoRegisterClassObject(&CLASS_ID, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
            .map_err(|error| format!("CoRegisterClassObject: {error}"))?;
    }
    Ok(())
}

/// Set a text value under the user's registry, and create its key when it is
/// missing. An empty `name` is the key's default value.
fn set_registry_text(subkey: &str, name: &str, value: &str) -> Result<(), String> {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            (wide.len() * 2) as u32,
        )
    };
    if status.0 == 0 {
        Ok(())
    } else {
        Err(format!("Registry error: {status:?}"))
    }
}
