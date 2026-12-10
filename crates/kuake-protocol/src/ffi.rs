//! C ABI：三端（Windows / Linux / Android）共用的唯一入口。
//!
//! 跨语言边界只传 **JSON 字符串**，不传结构体——结构体布局随编译器变化，
//! 而 JSON 在 Kotlin / C# / C 里都能解析，出错也只会是「解析失败」而不是内存踩踏。

use std::ffi::{c_char, CStr, CString};

/// 解析一个 `kuake://` / 夸克分享链接。
///
/// 成功返回 JSON（含 `kind` 字段），失败返回 `{"error": "<原因>"}`；
/// 返回的指针必须用 [`kuake_protocol_free`] 释放。
/// 传入空指针或非 UTF-8 返回 NULL（调用方不要释放 NULL）。
#[no_mangle]
/// # Safety
///
/// `input` 必须是非空且以 NUL 结尾的 C 字符串指针，并在整个调用期间保持有效。
pub unsafe extern "C" fn kuake_protocol_parse(input: *const c_char) -> *mut c_char {
    if input.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: 调用方保证指针在整个调用期间有效；空指针已在上面排除。
    let Ok(text) = CStr::from_ptr(input).to_str() else {
        return std::ptr::null_mut();
    };

    let payload = match super::parse(text) {
        Ok(target) => serde_json::json!({
            "ok": true,
            "kind": target.kind(),
            "target": target,
        }),
        Err(err) => serde_json::json!({ "ok": false, "error": err.to_string() }),
    };
    CString::new(payload.to_string())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// 释放 [`kuake_protocol_parse`] 返回的字符串。传 NULL 安全（空操作）。
#[no_mangle]
/// # Safety
///
/// `ptr` 必须来自 [`kuake_protocol_parse`] 的返回值，且只能释放一次；NULL 安全。
pub unsafe extern "C" fn kuake_protocol_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: 指针来自 CString::into_raw，且只能释放一次。
    drop(CString::from_raw(ptr));
}

/// 解析失败时也能拿到错误消息的便捷版本：返回 0 = 成功，1 = 协议错误，2 = 入参非法。
#[no_mangle]
/// # Safety
///
/// 同 [`kuake_protocol_parse`]：`input` 为非空 NUL 结尾且调用期间有效。
pub unsafe extern "C" fn kuake_protocol_check(input: *const c_char) -> i32 {
    if input.is_null() {
        return 2;
    }
    // SAFETY: 同上。
    let Ok(text) = CStr::from_ptr(input).to_str() else {
        return 2;
    };
    i32::from(super::parse(text).is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(s: &str) -> String {
        let c = CString::new(s).expect("cstring");
        let out = unsafe { kuake_protocol_parse(c.as_ptr()) };
        assert!(!out.is_null(), "解析结果不应为空");
        // SAFETY: out 来自本函数，读完即释放。
        let text = unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned();
        unsafe { kuake_protocol_free(out) };
        text
    }

    #[test]
    fn ok_payload_is_json_with_kind() {
        let out = roundtrip("kuake://book/onepiece?c=3&p=12");
        assert!(out.contains("\"ok\":true"), "{out}");
        assert!(out.contains("\"kind\":\"book\""), "{out}");
        assert!(out.contains("\"page\":12"), "{out}");
    }

    #[test]
    fn bad_payload_reports_error_not_panic() {
        let out = roundtrip("https://example.com/x");
        assert!(out.contains("\"ok\":false"), "{out}");
        assert!(out.contains("不是 kuake 协议链接"), "{out}");
    }

    #[test]
    fn null_and_free_are_safe() {
        assert!(unsafe { kuake_protocol_parse(std::ptr::null()) }.is_null());
        unsafe { kuake_protocol_free(std::ptr::null_mut()) };
        assert_eq!(unsafe { kuake_protocol_check(std::ptr::null()) }, 2);
    }
}
