//! Fetching documents, and new versions of the program.
use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Networking::WinHttp::*;

struct Handle(*mut c_void);
impl Handle {
    fn new(p: *mut c_void) -> Result<Handle> {
        if p.is_null() {
            Err(Error::from_thread())
        } else {
            Ok(Handle(p))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

const LIMIT: usize = 8 << 20;

pub fn get(url: &str) -> Result<String> {
    fetch(url, LIMIT, |_| {}).map(|b| String::from_utf8_lossy(&b).into_owned())
}
/// The server has answered that there is no such thing.
pub fn missing(e: &Error) -> bool {
    e.code() == status(404)
}
fn status(code: u32) -> HRESULT {
    HRESULT(0x8019_0000u32 as i32 | code as i32)
}

/// Not more than about `limit` bytes. `so_far` hears how many there are.
pub fn fetch(url: &str, limit: usize, mut so_far: impl FnMut(usize)) -> Result<Vec<u8>> {
    if url.is_empty() || url.contains('\0') {
        return Err(E_INVALIDARG.into());
    }
    unsafe {
        let wide: Vec<u16> = url.encode_utf16().collect();
        let mut u = URL_COMPONENTS { dwStructSize: size_of::<URL_COMPONENTS>() as u32, dwHostNameLength: u32::MAX, dwUrlPathLength: u32::MAX, ..Default::default() };
        WinHttpCrackUrl(&wide, 0, &mut u)?;
        if u.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS
            || u.lpszHostName.0.is_null()
            || u.dwHostNameLength == 0
            || u.lpszUrlPath.0.is_null()
        {
            return Err(E_INVALIDARG.into());
        }
        let path_len = wide.as_ptr_range().end.offset_from(u.lpszUrlPath.0);
        if path_len < 0 {
            return Err(E_INVALIDARG.into());
        }
        let host = HSTRING::from_wide(std::slice::from_raw_parts(u.lpszHostName.0, u.dwHostNameLength as usize));
        let path = HSTRING::from_wide(std::slice::from_raw_parts(u.lpszUrlPath.0, path_len as usize));
        let agent = HSTRING::from(concat!("Smooth-Pro/", env!("CARGO_PKG_VERSION")));
        let s = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        WinHttpSetTimeouts(s.0, 5000, 5000, 5000, 10000)?;
        let c = Handle::new(WinHttpConnect(s.0, &host, u.nPort, 0))?;
        let r = Handle::new(WinHttpOpenRequest(c.0, w!("GET"), &path, None, None, std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        WinHttpSetOption(Some(r.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&redirect_policy.to_ne_bytes()))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, None, Some(&mut code as *mut _ as _), &mut n, std::ptr::null_mut())?;
        if code != 200 {
            return Err(Error::new(status(code), format!("HTTP {code}")));
        }
        let mut out = vec![];
        let mut b = [0u8; 16384];
        loop {
            let mut n = 0;
            WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut n)?;
            if n == 0 {
                break;
            }
            if out.len().saturating_add(n as usize) > limit {
                return Err(Error::new(E_INVALIDARG, "Response exceeds size limit"));
            }
            out.extend_from_slice(&b[..n as usize]);
            so_far(out.len());
        }
        Ok(out)
    }
}

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
}

pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, limit: usize) -> Result<Response> {
    if url.is_empty() || url.contains('\0') {
        return Err(E_INVALIDARG.into());
    }
    unsafe {
        let wide: Vec<u16> = url.encode_utf16().collect();
        let mut u = URL_COMPONENTS { dwStructSize: size_of::<URL_COMPONENTS>() as u32, dwHostNameLength: u32::MAX, dwUrlPathLength: u32::MAX, ..Default::default() };
        WinHttpCrackUrl(&wide, 0, &mut u)?;
        if u.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS
            || u.lpszHostName.0.is_null()
            || u.dwHostNameLength == 0
            || u.lpszUrlPath.0.is_null()
        {
            return Err(E_INVALIDARG.into());
        }
        let path_len = wide.as_ptr_range().end.offset_from(u.lpszUrlPath.0);
        if path_len < 0 {
            return Err(E_INVALIDARG.into());
        }
        let host = HSTRING::from_wide(std::slice::from_raw_parts(u.lpszHostName.0, u.dwHostNameLength as usize));
        let path = HSTRING::from_wide(std::slice::from_raw_parts(u.lpszUrlPath.0, path_len as usize));
        let method_h = HSTRING::from(method);
        let agent = HSTRING::from(concat!("Smooth-Pro/", env!("CARGO_PKG_VERSION")));
        let s = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        WinHttpSetTimeouts(s.0, 5000, 5000, 10000, 15000)?;
        let c = Handle::new(WinHttpConnect(s.0, &host, u.nPort, 0))?;
        let r = Handle::new(WinHttpOpenRequest(c.0, &method_h, &path, None, None, std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        WinHttpSetOption(Some(r.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&redirect_policy.to_ne_bytes()))?;
        for &(k, v) in headers {
            let line = format!("{k}: {v}\r\n");
            let hdr: Vec<u16> = line.encode_utf16().collect();
            let _ = WinHttpAddRequestHeaders(r.0, &hdr, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE);
        }
        let (ptr, len) = match body {
            Some(data) if !data.is_empty() => (Some(data.as_ptr() as *const c_void), u32::try_from(data.len()).map_err(|_| Error::from(E_INVALIDARG))?),
            _ => (None, 0),
        };
        WinHttpSendRequest(r.0, None, ptr, len, len, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, None, Some(&mut code as *mut _ as _), &mut n, std::ptr::null_mut())?;
        let mut out = vec![];
        let mut b = [0u8; 16384];
        if code != 204 {
            loop {
                let mut read = 0;
                WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut read)?;
                if read == 0 {
                    break;
                }
                if out.len().saturating_add(read as usize) > limit {
                    return Err(Error::new(E_INVALIDARG, "Response exceeds size limit"));
                }
                out.extend_from_slice(&b[..read as usize]);
            }
        }
        Ok(Response { status: code, body: out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_https_and_malformed_urls() {
        assert!(fetch("http://example.com/data", 1024, |_| {}).is_err());
        assert!(fetch("", 1024, |_| {}).is_err());
        assert!(fetch("not a url", 1024, |_| {}).is_err());
        assert!(fetch("https:///missing-host", 1024, |_| {}).is_err());
        assert!(request("POST", "http://example.com/data", &[], None, 1024).is_err());
        assert!(request("GET", "", &[], None, 1024).is_err());
    }
}
