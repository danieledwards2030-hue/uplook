//! The user's own part of the Windows registry: text values under `HKEY_CURRENT_USER`.

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::HSTRING;

pub fn set(key: &str, name: &str, value: &str) -> Result<(), String> {
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let bytes = size_of_val(&wide[..]) as u32;
    let done = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            bytes,
        )
    };
    done.ok().map_err(|error| error.message())
}

pub fn get(key: &str, name: &str) -> Option<String> {
    let mut wide = vec![0u16; 2048];
    let mut bytes = size_of_val(&wide[..]) as u32;
    let done = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(wide.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    done.ok().ok()?;
    let text = wide.split(|unit| *unit == 0).next()?;
    Some(String::from_utf16_lossy(text))
}

pub fn remove(key: &str, name: &str) {
    let _ =
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
}
