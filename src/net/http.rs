//! HTTP over WinHTTP (the system's TLS and proxy settings, no C dependencies): what the original
//! had in `fetch`. Blocking: call from a worker (`rt::spawn`). Port of `src/services/online-http.ts`
//! (getJson, postJson, graphql, nextLink) on top.

use std::ffi::c_void;
use std::sync::OnceLock;

use serde_json::Value;
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR};

/// An HTTP error with its status (0: no response, the network failed).
#[derive(Clone, Debug, PartialEq)]
pub struct HttpError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    /// Lower-case names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A WinHTTP session with the given user agent, answers gzip-decoded.
fn open_session(agent: &str) -> *mut c_void {
    unsafe {
        let h = WinHttpOpen(
            &HSTRING::from(agent),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if !h.is_null() {
            // gzip and deflate, as a browser's fetch.
            // gzip only: WinHTTP aborted reading deflate answers (Open-Meteo) with "operation cancelled".
            let flags: u32 = 0x1; // WINHTTP_DECOMPRESSION_FLAG_GZIP
            let _ = WinHttpSetOption(
                Some(h),
                WINHTTP_OPTION_DECOMPRESSION,
                Some(std::slice::from_raw_parts(&flags as *const u32 as *const u8, 4)),
            );
        }
        h
    }
}

/// The session handle, shared by every request (WinHTTP handles are thread-safe).
fn session() -> Option<*mut c_void> {
    static SESSION: OnceLock<usize> = OnceLock::new();
    let h = *SESSION.get_or_init(|| open_session("WindowsBar") as usize);
    (h != 0).then_some(h as *mut c_void)
}

/// A session of its own: its own user agent and its own cookie jar (WinHTTP keeps the cookies a
/// server sets per session), for a sign-in whose steps must share cookies no other request sees.
pub struct Session(*mut c_void);

// WinHTTP session handles may be used from any thread.
unsafe impl Send for Session {}

impl Session {
    pub fn new(agent: &str) -> Result<Session, HttpError> {
        let h = open_session(agent);
        if h.is_null() {
            return Err(net_error("WinHttpOpen"));
        }
        Ok(Session(h))
    }

    /// One request in this session (see `request`).
    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        timeout_ms: u32,
    ) -> Result<Response, HttpError> {
        request_on(self.0, method, url, headers, body, timeout_ms)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn net_error(what: &str) -> HttpError {
    let e = windows::core::Error::from_win32();
    HttpError {
        status: 0,
        message: format!("{what}: {}", e.message()),
    }
}

/// One request; `timeout_ms` bounds resolving, connecting, sending and receiving.
pub fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<Response, HttpError> {
    let session = session().ok_or_else(|| net_error("WinHttpOpen"))?;
    request_on(session, method, url, headers, body, timeout_ms)
}

fn request_on(
    session: *mut c_void,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<Response, HttpError> {
    let url_w: Vec<u16> = url.encode_utf16().collect();
    let mut host = vec![0u16; 256];
    let mut path = vec![0u16; 4096];
    let mut parts = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        dwSchemeLength: 1,
        dwExtraInfoLength: 1,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&url_w, 0, &mut parts).map_err(|e| HttpError {
            status: 0,
            message: format!("bad url {url}: {e}"),
        })?;
        let host = String::from_utf16_lossy(&host[..parts.dwHostNameLength as usize]);
        let mut target = String::from_utf16_lossy(&path[..parts.dwUrlPathLength as usize]);
        if !parts.lpszExtraInfo.is_null() && parts.dwExtraInfoLength > 0 {
            target.push_str(&String::from_utf16_lossy(std::slice::from_raw_parts(
                parts.lpszExtraInfo.0,
                parts.dwExtraInfoLength as usize,
            )));
        }
        if target.is_empty() {
            target.push('/');
        }
        let t = timeout_ms as i32;
        let _ = WinHttpSetTimeouts(session, t, t, t, t);
        let connect = Handle(WinHttpConnect(session, &HSTRING::from(host.as_str()), parts.nPort, 0));
        if connect.0.is_null() {
            return Err(net_error("connect"));
        }
        let secure = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
        let req = Handle(WinHttpOpenRequest(
            connect.0,
            &HSTRING::from(method),
            &HSTRING::from(target.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if secure {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            },
        ));
        if req.0.is_null() {
            return Err(net_error("request"));
        }
        let header_text: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let header_w: Vec<u16> = header_text.encode_utf16().collect();
        let body = body.unwrap_or(&[]);
        WinHttpSendRequest(
            req.0,
            (!header_w.is_empty()).then_some(header_w.as_slice()),
            (!body.is_empty()).then_some(body.as_ptr() as *const c_void),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .map_err(|_| net_error("send"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| net_error("receive"))?;
        let mut status = 0u32;
        let mut size = 4u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        );
        // Raw headers: ask the size first.
        let mut len = 0u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            PCWSTR::null(),
            None,
            &mut len,
            std::ptr::null_mut(),
        );
        let mut raw = vec![0u16; (len as usize / 2) + 1];
        let mut parsed = Vec::new();
        if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            PCWSTR::null(),
            Some(raw.as_mut_ptr() as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let text = String::from_utf16_lossy(&raw[..len as usize / 2]);
            for line in text.split("\r\n").skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    parsed.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
            }
        }
        let mut data = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(req.0, &mut available).is_err() {
                return Err(net_error("read"));
            }
            if available == 0 {
                break;
            }
            let start = data.len();
            data.resize(start + available as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(req.0, data[start..].as_mut_ptr() as *mut c_void, available, &mut read)
                .map_err(|_| net_error("read"))?;
            data.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok(Response {
            status: status as u16,
            headers: parsed,
            body: data,
        })
    }
}

fn parse_json(res: Response, label: &str) -> Result<(Value, Response), HttpError> {
    if !res.ok() {
        let detail: String = res.text().chars().take(160).collect();
        let message = if detail.is_empty() {
            format!("{label} {}", res.status)
        } else {
            format!("{label} {}: {detail}", res.status)
        };
        return Err(HttpError {
            status: res.status,
            message,
        });
    }
    let v = serde_json::from_slice(&res.body).map_err(|e| HttpError {
        status: res.status,
        message: format!("{label}: {e}"),
    })?;
    Ok((v, res))
}

fn with_accept(headers: &[(&str, &str)], json_body: bool) -> Vec<(String, String)> {
    let mut h = vec![("Accept".to_string(), "application/json".to_string())];
    if json_body {
        h.push(("Content-Type".into(), "application/json".into()));
    }
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    h
}

/// `getJson`: GET + JSON, an `HttpError("<label> <status>: <detail>")` otherwise.
pub fn get_json(url: &str, headers: &[(&str, &str)], label: &str) -> Result<(Value, Response), HttpError> {
    parse_json(request("GET", url, &with_accept(headers, false), None, 15_000)?, label)
}

/// `postJson`.
pub fn post_json(url: &str, payload: &Value, headers: &[(&str, &str)], label: &str) -> Result<Value, HttpError> {
    let body = payload.to_string();
    parse_json(
        request("POST", url, &with_accept(headers, true), Some(body.as_bytes()), 15_000)?,
        label,
    )
    .map(|(v, _)| v)
}

/// GraphQL POST that fails on `errors`.
pub fn graphql(
    url: &str,
    query: &str,
    variables: Value,
    headers: &[(&str, &str)],
    label: &str,
) -> Result<Value, HttpError> {
    let body = post_json(
        url,
        &serde_json::json!({ "query": query, "variables": variables }),
        headers,
        label,
    )?;
    if let Some(e) = body.get("errors").and_then(|e| e.as_array()).and_then(|a| a.first()) {
        let msg = e.get("message").and_then(Value::as_str).unwrap_or("error");
        return Err(HttpError {
            status: 200,
            message: format!("{label}: {msg}"),
        });
    }
    body.get("data").cloned().filter(|d| !d.is_null()).ok_or(HttpError {
        status: 200,
        message: format!("{label}: empty response"),
    })
}

/// The URL of rel="next" in a Link header (GitHub pagination).
pub fn next_link(link: Option<&str>) -> Option<String> {
    let link = link?;
    for part in link.split(',') {
        let (url, rel) = part.split_once(';')?;
        if rel.contains("rel=\"next\"") {
            return Some(url.trim().trim_start_matches('<').trim_end_matches('>').to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_links() {
        let l = r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last""#;
        assert_eq!(next_link(Some(l)).as_deref(), Some("https://api.github.com/x?page=2"));
        assert_eq!(next_link(Some(r#"<a>; rel="last""#)), None);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore = "network"]
    fn open_meteo() {
        for url in [
            "https://api.open-meteo.com/v1/forecast?latitude=52.2&longitude=21.0&timezone=auto&current=temperature_2m,weather_code",
            "https://ipwho.is/",
        ] {
            let r = request(
                "GET",
                url,
                &[("Accept".into(), "application/json".into())],
                None,
                15_000,
            );
            match r {
                Ok(r) => eprintln!(
                    "{url} -> {} {} bytes {:?}",
                    r.status,
                    r.body.len(),
                    r.header("content-encoding")
                ),
                Err(e) => eprintln!("{url} -> ERR {e}"),
            }
        }
    }
}
