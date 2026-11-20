//! The Robtic Rules 2 checker for the dashboard, as a WebAssembly module with a tiny C-style interface (no
//! wasm-bindgen, so any JavaScript host can load it):
//!
//! ```text
//! ptr = rrl_alloc(len)            // write the UTF-8 source at ptr
//! out = rrl_check(ptr, len)       // a u32 little-endian length, then that many bytes of JSON
//! rrl_free(out, 4 + length)       // and rrl_free(ptr, len)
//! ```
//!
//! The JSON is `{ "name": string|null, "diagnostics": [{severity, line, col, message}], "permissions": [string] }`.

/// The report as JSON: the same thing `rrl check` prints, for the dashboard.
pub fn check_json(src: &str) -> String {
    let (plugin, report) = rrl::check_source(src);
    serde_json::json!({
        "name": plugin.map(|p| p.name),
        "diagnostics": report.diagnostics,
        "permissions": report.permissions,
    })
    .to_string()
}

#[no_mangle]
pub extern "C" fn rrl_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `ptr` and `len` must come from `rrl_alloc` (or `rrl_check`'s result and its full length).
#[no_mangle]
pub unsafe extern "C" fn rrl_free(ptr: *mut u8, len: usize) {
    drop(Vec::from_raw_parts(ptr, 0, len.max(1)));
}

/// # Safety
/// `ptr` must point at `len` bytes written after `rrl_alloc(len)`.
#[no_mangle]
pub unsafe extern "C" fn rrl_check(ptr: *const u8, len: usize) -> *mut u8 {
    let bytes = std::slice::from_raw_parts(ptr, len);
    let src = String::from_utf8_lossy(bytes);
    let json = check_json(&src).into_bytes();
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    let p = out.as_mut_ptr();
    std::mem::forget(out);
    p
}

#[cfg(test)]
mod tests {
    #[test]
    fn reports_as_json() {
        let v: serde_json::Value = serde_json::from_str(&super::check_json("plugin \"T\" for system\nversion 1\nrule \"x\"\nwhen timer \"t\"\nthen react :a:\n")).unwrap();
        assert_eq!(v["name"], "T");
        let d = v["diagnostics"].as_array().unwrap().iter().find(|d| d["message"].as_str().unwrap().contains("needs a message")).expect("the react error");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["line"], 5);
    }
}
