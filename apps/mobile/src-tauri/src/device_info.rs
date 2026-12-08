//! What this phone is called, for rein-connect's device list (ADR-100).
//!
//! The view used to name the phone after its WebView's browser engine
//! ("rein · Chrome" on Android). The shell knows the device: its model on
//! Android ("Pixel 9", "Samsung SM-S921U"), "iPhone" or "iPad" on iOS.

use serde::Serialize;

/// The name and platform the app registers its connect device with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    /// The phone's model, or `None` when the system does not say.
    pub name: Option<String>,
    /// `android` or `ios` (`None` on a desktop build of this crate).
    pub platform: Option<&'static str>,
}

/// This phone's name and platform.
pub fn current() -> DeviceInfo {
    #[cfg(target_os = "android")]
    {
        DeviceInfo {
            name: android_name(
                &android_property("ro.product.manufacturer").unwrap_or_default(),
                &android_property("ro.product.model").unwrap_or_default(),
                &android_property("ro.product.marketname").unwrap_or_default(),
            ),
            platform: Some("android"),
        }
    }
    #[cfg(target_os = "ios")]
    {
        DeviceInfo {
            name: Some(ios_name(&ios_machine().unwrap_or_default()).to_owned()),
            platform: Some("ios"),
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        DeviceInfo {
            name: None,
            platform: None,
        }
    }
}

#[cfg(target_os = "android")]
fn android_property(name: &str) -> Option<String> {
    let name = std::ffi::CString::new(name).ok()?;
    // PROP_VALUE_MAX is 92 bytes, terminator included.
    let mut value = [0 as libc::c_char; 92];
    // SAFETY: `name` is NUL-terminated and `value` is PROP_VALUE_MAX long,
    // the most the call writes.
    let len = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    if len <= 0 {
        return None;
    }
    // SAFETY: the call NUL-terminates what it wrote.
    let value = unsafe { std::ffi::CStr::from_ptr(value.as_ptr()) };
    value.to_str().ok().map(str::to_owned)
}

#[cfg(target_os = "ios")]
fn ios_machine() -> Option<String> {
    let mut size: libc::size_t = 0;
    let name = c"hw.machine";
    // SAFETY: a null buffer asks only for the size.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || size == 0 || size > 256 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: `buffer` is `size` bytes long, as the call was told.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(size);
    String::from_utf8(buffer[..end].to_vec()).ok()
}

/// An Android phone's name from its system properties: the market name when
/// the maker sets one, else the model, led by the maker unless the model
/// already says it or the maker is Google (whose models read "Pixel 9").
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn android_name(manufacturer: &str, model: &str, market_name: &str) -> Option<String> {
    let market_name = market_name.trim();
    if !market_name.is_empty() {
        return Some(market_name.chars().take(64).collect());
    }
    let model = model.trim();
    let manufacturer = manufacturer.trim();
    if model.is_empty() {
        return None;
    }
    let lower_model = model.to_lowercase();
    let lower_maker = manufacturer.to_lowercase();
    let name = if manufacturer.is_empty()
        || lower_maker == "google"
        || lower_model.starts_with(&lower_maker)
    {
        model.to_owned()
    } else {
        let mut maker = manufacturer.chars();
        let maker = match maker.next() {
            Some(first) => first.to_uppercase().chain(maker).collect::<String>(),
            None => String::new(),
        };
        format!("{maker} {model}")
    };
    Some(name.chars().take(64).collect())
}

/// An Apple device's name from its machine identifier (`iPhone17,1`,
/// `iPad16,3`). Apple keeps the marketing names out of the system, so the
/// family is the name.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub fn ios_name(machine: &str) -> &'static str {
    if machine.starts_with("iPad") {
        "iPad"
    } else if machine.starts_with("iPod") {
        "iPod touch"
    } else {
        "iPhone"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_android_phone_is_named_by_its_model() {
        assert_eq!(
            android_name("Google", "Pixel 9", "").as_deref(),
            Some("Pixel 9")
        );
        assert_eq!(
            android_name("samsung", "SM-S921U", "").as_deref(),
            Some("Samsung SM-S921U")
        );
        assert_eq!(
            android_name("OnePlus", "OnePlus 12", "").as_deref(),
            Some("OnePlus 12")
        );
        assert_eq!(
            android_name("Xiaomi", "2311DRK48G", "Xiaomi 14").as_deref(),
            Some("Xiaomi 14")
        );
        assert_eq!(
            android_name("", "Pixel 8a", "").as_deref(),
            Some("Pixel 8a")
        );
        assert_eq!(android_name("Google", " ", ""), None);
    }

    #[test]
    fn an_apple_device_is_named_by_its_family() {
        assert_eq!(ios_name("iPhone17,1"), "iPhone");
        assert_eq!(ios_name("iPad16,3"), "iPad");
        assert_eq!(ios_name(""), "iPhone");
    }
}
