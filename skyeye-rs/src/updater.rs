use std::ffi::c_void;

use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

const RELEASE_API: &str = "https://api.github.com/repos/Volo-Mori/skyeye/releases/latest";
const ALLOWED_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_REDIRECTS: usize = 5;
const MAX_JSON_BYTES: usize = 512 * 1024;
const MAX_EXE_BYTES: usize = 24 * 1024 * 1024;

pub fn validate_update_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "only https:// URLs are permitted".to_string())?;
    if rest.contains('@') || rest.contains('\\') {
        return Err("invalid characters in update URL".to_string());
    }
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => {
            let pnum = p.parse::<u16>().map_err(|_| "invalid port".to_string())?;
            if pnum != 443 {
                return Err("only HTTPS port 443 is permitted".to_string());
            }
            (h, pnum)
        }
        None => (host_port, 443),
    };
    let host_lc = host.to_ascii_lowercase();
    if !ALLOWED_HOSTS.contains(&host_lc.as_str()) {
        return Err(format!("disallowed update host: {host_lc}"));
    }
    Ok((host_lc, port, path.to_string()))
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.exists() {
            let _ = std::fs::remove_file(old);
        }
    }
}

pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    let core = cleaned.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts.next()?.parse::<u32>().ok()?;
    let pat = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((maj, min, pat))
}

/// Pure Rust FIPS 180-4 SHA-256 returning lowercase 64-char hex.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, hh];
        for (slot, v) in h.iter_mut().zip(vals) {
            *slot = slot.wrapping_add(v);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

pub fn parse_sha256_text(raw: &str) -> Option<String> {
    let tok = raw.split_whitespace().next()?.trim().to_ascii_lowercase();
    if tok.len() == 64 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(tok)
    } else {
        None
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn winhttp_get_bytes(start_url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut cur_url = start_url.to_string();
    for _hop in 0..=MAX_REDIRECTS {
        let (host, port, path) = validate_update_url(&cur_url)?;

        unsafe {
            let h_session = WinHttpOpen(
                w!("SkyEye-Updater/3.0"),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                None,
                None,
                0,
            );
            if h_session.is_null() {
                return Err("WinHttpOpen failed".to_string());
            }
            let _ = WinHttpSetTimeouts(h_session, 4000, 4000, 4000, 10_000);

            // Disable automatic redirects so every redirect hop is checked against ALLOWED_HOSTS.
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            let _ = WinHttpSetOption(
                Some(h_session),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(std::slice::from_raw_parts(
                    &policy as *const u32 as *const u8,
                    std::mem::size_of::<u32>(),
                )),
            );

            let host_w = to_wide_null(&host);
            let h_conn = WinHttpConnect(h_session, PCWSTR(host_w.as_ptr()), port, 0);
            if h_conn.is_null() {
                let _ = WinHttpCloseHandle(h_session);
                return Err("WinHttpConnect failed".to_string());
            }

            let path_w = to_wide_null(&path);
            let h_req = WinHttpOpenRequest(
                h_conn,
                w!("GET"),
                PCWSTR(path_w.as_ptr()),
                None,
                None,
                std::ptr::null_mut(),
                WINHTTP_FLAG_SECURE,
            );
            if h_req.is_null() {
                let _ = WinHttpCloseHandle(h_conn);
                let _ = WinHttpCloseHandle(h_session);
                return Err("WinHttpOpenRequest failed".to_string());
            }

            let hdrs = to_wide_null("Accept: application/vnd.github+json\r\n");
            let sent = WinHttpSendRequest(
                h_req,
                Some(&hdrs[..hdrs.len() - 1]),
                None,
                0,
                0,
                0,
            )
            .is_ok();
            let recvd = sent && WinHttpReceiveResponse(h_req, std::ptr::null_mut()).is_ok();
            if !recvd {
                let _ = WinHttpCloseHandle(h_req);
                let _ = WinHttpCloseHandle(h_conn);
                let _ = WinHttpCloseHandle(h_session);
                return Err("HTTPS request failed".to_string());
            }

            let mut status: u32 = 0;
            let mut status_sz = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut status as *mut u32 as *mut c_void),
                &mut status_sz,
                std::ptr::null_mut(),
            );

            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let mut loc_sz: u32 = 0;
                let _ = WinHttpQueryHeaders(
                    h_req,
                    WINHTTP_QUERY_LOCATION,
                    None,
                    None,
                    &mut loc_sz,
                    std::ptr::null_mut(),
                );
                let next_url = if loc_sz > 0 && loc_sz <= 8192 {
                    let mut buf = vec![0u16; (loc_sz as usize) / 2 + 1];
                    if WinHttpQueryHeaders(
                        h_req,
                        WINHTTP_QUERY_LOCATION,
                        None,
                        Some(buf.as_mut_ptr() as *mut c_void),
                        &mut loc_sz,
                        std::ptr::null_mut(),
                    )
                    .is_ok()
                    {
                        let len = (loc_sz as usize) / 2;
                        String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                let _ = WinHttpCloseHandle(h_req);
                let _ = WinHttpCloseHandle(h_conn);
                let _ = WinHttpCloseHandle(h_session);
                if next_url.is_empty() {
                    return Err("redirect missing Location header".to_string());
                }
                cur_url = next_url;
                continue;
            }

            if !(200..300).contains(&status) {
                let _ = WinHttpCloseHandle(h_req);
                let _ = WinHttpCloseHandle(h_conn);
                let _ = WinHttpCloseHandle(h_session);
                return Err(format!("HTTP {status}"));
            }

            let mut out = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(h_req, &mut avail).is_err() || avail == 0 {
                    break;
                }
                if out.len() + (avail as usize) > max_bytes {
                    let _ = WinHttpCloseHandle(h_req);
                    let _ = WinHttpCloseHandle(h_conn);
                    let _ = WinHttpCloseHandle(h_session);
                    return Err("download exceeds maximum allowed size".to_string());
                }
                let mut chunk = vec![0u8; avail as usize];
                let mut read: u32 = 0;
                if WinHttpReadData(
                    h_req,
                    chunk.as_mut_ptr() as *mut c_void,
                    avail,
                    &mut read,
                )
                .is_err()
                    || read == 0
                {
                    break;
                }
                out.extend_from_slice(&chunk[..read as usize]);
            }

            let _ = WinHttpCloseHandle(h_req);
            let _ = WinHttpCloseHandle(h_conn);
            let _ = WinHttpCloseHandle(h_session);
            return Ok(out);
        }
    }
    Err("too many redirects".to_string())
}

pub fn run_update(check_only: bool) -> i32 {
    let current = env!("CARGO_PKG_VERSION");
    let raw = match winhttp_get_bytes(RELEASE_API, MAX_JSON_BYTES) {
        Ok(b) => b,
        Err(e) => {
            if check_only {
                let info = json!({
                    "ok": false,
                    "current": current,
                    "update_available": false,
                    "error": e,
                });
                println!("{}", serde_json::to_string_pretty(&info).unwrap_or_else(|_| info.to_string()));
                return 0;
            }
            eprintln!("Update check failed: {e}");
            return 1;
        }
    };

    let rel: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Invalid GitHub release JSON: {e}");
            return 1;
        }
    };
    let latest_tag = rel.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
    let cur_v = parse_semver(current);
    let lat_v = parse_semver(latest_tag);
    let update_available = matches!((cur_v, lat_v), (Some(c), Some(l)) if l > c);

    let mut exe_url = None;
    let mut sha_url = None;
    if let Some(assets) = rel.get("assets").and_then(|v| v.as_array()) {
        for a in assets {
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let dl = a.get("browser_download_url").and_then(|v| v.as_str());
            if name.eq_ignore_ascii_case("skyeye.exe") {
                exe_url = dl.map(str::to_string);
            } else if name.eq_ignore_ascii_case("skyeye.exe.sha256") {
                sha_url = dl.map(str::to_string);
            }
        }
    }

    if check_only {
        let info = json!({
            "ok": true,
            "current": current,
            "latest": latest_tag,
            "update_available": update_available,
            "asset_url": exe_url,
            "sha256_url": sha_url,
        });
        println!("{}", serde_json::to_string_pretty(&info).unwrap_or_else(|_| info.to_string()));
        return 0;
    }

    if !update_available {
        println!("SkyEye v{current} is already up to date (latest: {latest_tag}).");
        return 0;
    }

    let (Some(exe_u), Some(sha_u)) = (exe_url, sha_url) else {
        eprintln!("Release {latest_tag} missing skyeye.exe or skyeye.exe.sha256 asset (fail-closed).");
        return 1;
    };

    let sha_raw = match winhttp_get_bytes(&sha_u, 4096) {
        Ok(b) => String::from_utf8_lossy(&b).to_string(),
        Err(e) => {
            eprintln!("Failed downloading SHA-256 checksum: {e}");
            return 1;
        }
    };
    let Some(expected_sha) = parse_sha256_text(&sha_raw) else {
        eprintln!("Invalid skyeye.exe.sha256 format (fail-closed).");
        return 1;
    };

    let exe_bytes = match winhttp_get_bytes(&exe_u, MAX_EXE_BYTES) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed downloading skyeye.exe: {e}");
            return 1;
        }
    };

    let actual_sha = sha256_hex(&exe_bytes);
    let matches_hash: bool = actual_sha
        .as_bytes()
        .ct_eq(expected_sha.as_bytes())
        .into();
    if !matches_hash {
        eprintln!("SHA-256 mismatch! expected={expected_sha} actual={actual_sha} (aborted)");
        return 1;
    }

    let Ok(cur_exe) = std::env::current_exe() else {
        eprintln!("Cannot resolve current_exe path.");
        return 1;
    };
    let new_path = cur_exe.with_extension("exe.new");
    let old_path = cur_exe.with_extension("exe.old");
    if let Err(e) = std::fs::write(&new_path, &exe_bytes) {
        eprintln!("Failed writing {}: {e}", new_path.display());
        return 1;
    }
    let _ = std::fs::remove_file(&old_path);
    if let Err(e) = std::fs::rename(&cur_exe, &old_path) {
        let _ = std::fs::remove_file(&new_path);
        eprintln!("Failed moving running executable: {e}");
        return 1;
    }
    if let Err(e) = std::fs::rename(&new_path, &cur_exe) {
        let _ = std::fs::rename(&old_path, &cur_exe);
        eprintln!("Failed installing {}: {e}", cur_exe.display());
        return 1;
    }

    println!("Updated SkyEye to {latest_tag} (SHA-256 verified). Restart SkyEye to use the new build.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_semver_work() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(parse_semver("v3.0.0"), Some((3, 0, 0)));
        assert_eq!(parse_semver("2.4.1"), Some((2, 4, 1)));
        assert!(parse_semver("v3.0.0").unwrap() > parse_semver("2.4.0").unwrap());
        assert_eq!(
            parse_sha256_text("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  skyeye.exe\n"),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string())
        );
        assert!(validate_update_url(RELEASE_API).is_ok());
        assert!(validate_update_url("https://github.com/Volo-Mori/skyeye/releases/download/v3.0.0/skyeye.exe").is_ok());
        assert!(validate_update_url("https://objects.githubusercontent.com/abc").is_ok());
        assert!(validate_update_url("https://release-assets.githubusercontent.com/abc").is_ok());
        assert!(validate_update_url("http://api.github.com/foo").is_err());
        assert!(validate_update_url("https://evil.example/skyeye.exe").is_err());
        assert!(validate_update_url("https://github.com@evil.example/skyeye.exe").is_err());
        assert!(validate_update_url("https://github.com:8443/skyeye.exe").is_err());
    }
}
