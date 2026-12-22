use crate::settings;
use aidoku::{
	Result,
	alloc::{String, Vec, format},
	imports::net::{Request, Response},
	prelude::*,
};
use core::str;
use dlsite_common::debug_print;

pub(super) const PLAY_REFERER: &str = "https://play.dlsite.com/";
const PLAY_AUTHORIZE_URL: &str = "https://play.dlsite.com/api/authorize";
const PLAY_LOGIN_URL: &str = "https://play.dlsite.com/login/";
/// dlsite-async `PlayAPI` uses plain `aiohttp.ClientSession` — no browser `Origin` / `Sec-Fetch-*` / `X-Requested-With`.
const PLAY_AIOHTTP_USER_AGENT: &str = "Python/3.12 aiohttp/3.11.16";
/// CDN / optimized assets: keep a real browser UA so hotlink rules stay happy.
const PLAY_IMAGE_USER_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";

pub(super) const PLAY_API: &str = "https://play.dlsite.com/api/v3";
pub(super) const PLAY_DL_API: &str = "https://play.dl.dlsite.com/api/v3";
pub(super) const PLAY_BASE: &str = "https://play.dlsite.com";

pub(super) fn hex_digit(b: u8) -> Option<u8> {
	match b {
		b'0'..=b'9' => Some(b - b'0'),
		b'a'..=b'f' => Some(10 + b - b'a'),
		b'A'..=b'F' => Some(10 + b - b'A'),
		_ => None,
	}
}

/// Browser stacks send `X-XSRF-TOKEN` as URL-decoded cookie value (see Laravel / axios).
pub(crate) fn percent_decode_cookie_value(input: &str) -> String {
	let bytes = input.as_bytes();
	let mut out: Vec<u8> = Vec::new();
	let mut i = 0usize;
	while i < bytes.len() {
		if bytes[i] == b'%'
			&& i + 2 < bytes.len()
			&& let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2]))
		{
			out.push(hi * 16 + lo);
			i += 3;
			continue;
		}
		out.push(bytes[i]);
		i += 1;
	}
	String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn xsrf_token_for_header(cookie_header: &str) -> Option<String> {
	for part in cookie_header.split(';') {
		let p = part.trim();
		let Some((name, value)) = p.split_once('=') else {
			continue;
		};
		if name.trim().eq_ignore_ascii_case("XSRF-TOKEN") {
			let v = value.trim();
			if !v.is_empty() {
				return Some(percent_decode_cookie_value(v));
			}
		}
	}
	None
}

fn is_http_token_char(b: u8) -> bool {
	matches!(
		b,
		b'!' | b'#'
			| b'$'
			| b'%'
			| b'&'
			| b'\''
			| b'*'
			| b'+'
			| b'-'
			| b'.'
			| b'^'
			| b'_'
			| b'`'
			| b'|'
			| b'~'
			| b'0'..=b'9'
			| b'A'..=b'Z'
			| b'a'..=b'z'
	)
}

/// Check whether `rest` (the text immediately following a `,` in a joined
/// `Set-Cookie` header) begins a new `<cookie-name>=<value>` entry rather than
/// continuing an `Expires=Tue, 22 Dec ...` date value.
fn starts_new_set_cookie(rest: &str) -> bool {
	let trimmed = rest.trim_start();
	let head = trimmed.split([';', ',']).next().unwrap_or("");
	let Some((name, _)) = head.split_once('=') else {
		return false;
	};
	let name = name.trim();
	!name.is_empty() && name.bytes().all(is_http_token_char)
}

/// Split Aidoku's comma-joined `Set-Cookie` header into individual cookie
/// strings without breaking on commas inside `Expires=Tue, 22 Dec ...` dates
/// or quoted attribute values.
pub(super) fn split_set_cookie_header(header: &str) -> Vec<&str> {
	let mut entries = Vec::new();
	let bytes = header.as_bytes();
	let mut start = 0usize;
	let mut in_quotes = false;
	let mut escaped = false;

	for (i, &b) in bytes.iter().enumerate() {
		if in_quotes {
			if escaped {
				escaped = false;
			} else if b == b'\\' {
				escaped = true;
			} else if b == b'"' {
				in_quotes = false;
			}
			continue;
		}
		if b == b'"' {
			in_quotes = true;
			continue;
		}
		if b == b',' && starts_new_set_cookie(&header[i + 1..]) {
			let segment = header[start..i].trim();
			if !segment.is_empty() {
				entries.push(segment);
			}
			start = i + 1;
		}
	}

	let tail = header[start..].trim();
	if !tail.is_empty() {
		entries.push(tail);
	}
	entries
}

/// Extract the last non-deleted raw value for `target_name` from a
/// (potentially comma-joined) `Set-Cookie` header.
pub(super) fn extract_set_cookie_value(set_cookie_header: &str, target_name: &str) -> Option<String> {
	let mut found: Option<String> = None;

	for entry in split_set_cookie_header(set_cookie_header) {
		let mut parts = entry.split(';');
		let Some(name_value) = parts.next() else {
			continue;
		};
		let Some((name, raw_value)) = name_value.trim().split_once('=') else {
			continue;
		};
		if !name.trim().eq_ignore_ascii_case(target_name) {
			continue;
		}

		// Skip cookie deletions (`Max-Age=0` / negative `Max-Age`).
		let is_deleted_max_age = parts.any(|attr| {
			attr.trim()
				.split_once('=')
				.is_some_and(|(k, v)| {
					k.trim().eq_ignore_ascii_case("max-age")
						&& v.trim().parse::<i64>().is_ok_and(|n| n <= 0)
				})
		});
		if is_deleted_max_age {
			continue;
		}

		let value = raw_value.trim();
		if value.is_empty() || value.eq_ignore_ascii_case("deleted") {
			continue;
		}
		found = Some(String::from(value));
	}

	found
}

/// Extract and URL-decode the rotated `XSRF-TOKEN` cookie value from a
/// (potentially comma-joined) `Set-Cookie` response header.
pub(super) fn extract_set_cookie_xsrf_token(set_cookie_header: &str) -> Option<String> {
	extract_set_cookie_value(set_cookie_header, "XSRF-TOKEN")
		.map(|v| percent_decode_cookie_value(&v))
}

fn response_set_cookie_header(resp: &Response) -> Option<String> {
	resp.get_header("Set-Cookie")
		.or_else(|| resp.get_header("set-cookie"))
}

/// Persist rotated `XSRF-TOKEN` and `play_session` values from Play response
/// `Set-Cookie` headers so `X-XSRF-TOKEN` stays in sync with
/// `HTTPCookieStorage.shared` and expired sessions can be tracked cleanly.
pub(super) fn sync_response_cookies(resp: &Response) {
	let Some(set_cookie) = response_set_cookie_header(resp) else {
		return;
	};
	if let Some(xsrf) = extract_set_cookie_xsrf_token(&set_cookie) {
		settings::set_xsrf_token(&xsrf);
		debug_print!(
			"[dlsite-play] synced XSRF-TOKEN from Set-Cookie ({} chars)",
			xsrf.len()
		);
	}
	if let Some(ps) = extract_set_cookie_value(&set_cookie, "play_session")
		&& !ps.starts_with("eyJ")
	{
		settings::set_current_play_session(&ps);
		debug_print!(
			"[dlsite-play] synced play_session from Set-Cookie ({} chars)",
			ps.len()
		);
	}
}

fn accept_for_url(url: &str) -> &'static str {
	if url.contains("/api/v3/") {
		return "application/json";
	}
	if url.contains("/api/") {
		return "application/json";
	}
	"*/*"
}

/// Build a GET request.  **No manual `Cookie` header** — Aidoku's runtime
/// injects cookies from `HTTPCookieStorage` (synced from the WebView's
/// `WKWebsiteDataStore.default()`).  Setting `Cookie` here would create
/// duplicates that confuse the server.
fn play_api_get(url: &str) -> Result<Request> {
	let accept = accept_for_url(url);
	let referer = url.contains("play.dl.dlsite.com").then_some(PLAY_REFERER);
	debug_print!("[dlsite-play] → GET {}", url);
	let mut req = Request::get(url)?
		.header("User-Agent", PLAY_AIOHTTP_USER_AGENT)
		.header("Accept", accept);
	if let Some(r) = referer {
		req = req.header("Referer", r);
	}
	Ok(req)
}

/// JSON / API GET.
pub(super) fn play_authenticated_get(url: &str) -> Result<Request> {
	play_api_get(url)
}

/// Optimized page images: browser UA + `Referer` (not aiohttp).
pub(crate) fn play_image_get(url: &str) -> Result<Request> {
	debug_print!("[dlsite-play] → GET {} (image)", url);
	let req = Request::get(url)?
		.header("User-Agent", PLAY_IMAGE_USER_AGENT)
		.header("Referer", PLAY_REFERER)
		.header("Accept", "image/webp,image/apng,image/*,*/*;q=0.8");
	Ok(req)
}

/// Build a POST request.  `X-XSRF-TOKEN` header is read from the latest
/// synced `xsrf_token` setting (falling back to the stored WebView cookie
/// snapshot for backwards compatibility).  Cookie header is left to Aidoku's
/// runtime.
pub(super) fn play_post_json(url: &str, body: &[u8]) -> Result<Request> {
	let xsrf = settings::get_xsrf_token().or_else(|| {
		settings::get_web_cookies()
			.as_deref()
			.and_then(xsrf_token_for_header)
	});
	let referer = url.contains("play.dl.dlsite.com").then_some(PLAY_REFERER);
	debug_print!("[dlsite-play] → POST {}", url);
	let mut req = Request::post(url)?
		.header("User-Agent", PLAY_AIOHTTP_USER_AGENT)
		.header("Accept", "application/json")
		.header("Content-Type", "application/json");
	if let Some(r) = referer {
		req = req.header("Referer", r);
	}
	if let Some(ref x) = xsrf {
		req = req.header("X-XSRF-TOKEN", x.as_str());
	}
	Ok(req.body(body))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthorizeOutcome {
	Authorized,
	Unauthenticated,
	OtherError(i32),
}

fn classify_authorize_response(
	status: i32,
	content_type: Option<&str>,
	set_cookie: Option<&str>,
	body: &[u8],
) -> AuthorizeOutcome {
	if status == 401 || status == 419 || (300..400).contains(&status) {
		return AuthorizeOutcome::Unauthenticated;
	}
	if !(200..300).contains(&status) {
		return AuthorizeOutcome::OtherError(status);
	}
	if let Some(ct) = content_type
		&& ct.to_ascii_lowercase().contains("text/html")
	{
		return AuthorizeOutcome::Unauthenticated;
	}
	if let Some(sc) = set_cookie
		&& let Some(ps) = extract_set_cookie_value(sc, "play_session")
		&& ps.starts_with("eyJ")
	{
		return AuthorizeOutcome::Unauthenticated;
	}
	if let Ok(text) = str::from_utf8(body) {
		let trimmed = text.trim_start();
		if trimmed.starts_with("<!")
			|| trimmed.starts_with("<html")
			|| trimmed.starts_with("<HTML")
		{
			return AuthorizeOutcome::Unauthenticated;
		}
	}
	AuthorizeOutcome::Authorized
}

fn call_play_authorize() -> Result<AuthorizeOutcome> {
	debug_print!("[dlsite-play] → GET {} (session refresh)", PLAY_AUTHORIZE_URL);
	let resp = Request::get(PLAY_AUTHORIZE_URL)?
		.header("User-Agent", PLAY_AIOHTTP_USER_AGENT)
		.header("Referer", PLAY_REFERER)
		.header("Accept", "application/json")
		.send()?;
	let status = resp.status_code();
	let content_type = resp
		.get_header("Content-Type")
		.or_else(|| resp.get_header("content-type"));
	let set_cookie = response_set_cookie_header(&resp);
	let body = resp.get_data().unwrap_or_default();
	sync_response_cookies(&resp);
	let outcome = classify_authorize_response(
		status,
		content_type.as_deref(),
		set_cookie.as_deref(),
		&body,
	);
	debug_print!(
		"[dlsite-play] /api/authorize HTTP {} content_type={:?} outcome={:?}",
		status,
		content_type,
		outcome
	);
	Ok(outcome)
}

/// 401-only recovery sequence: `GET /login/` (allowing Aidoku to follow
/// redirects with any still-valid `.dlsite.com` SSO cookies in
/// `HTTPCookieStorage.shared`), followed by `GET /api/authorize`.
///
/// Never call this when the Play session is already valid — `GET /login/`
/// triggers server-side session regeneration.
fn recover_session_via_login() -> Result<AuthorizeOutcome> {
	debug_print!("[dlsite-play] → GET {} (401 SSO recovery)", PLAY_LOGIN_URL);
	let login_resp = Request::get(PLAY_LOGIN_URL)?
		.header("User-Agent", PLAY_AIOHTTP_USER_AGENT)
		.header(
			"Accept",
			"text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
		)
		.send()?;
	let login_status = login_resp.status_code();
	let _ = login_resp.get_data();
	sync_response_cookies(&login_resp);
	debug_print!("[dlsite-play] /login/ recovery HTTP {}", login_status);
	call_play_authorize()
}

fn handle_unrecoverable_401() {
	debug_print!("[dlsite-play] session refresh failed; recording expired session and clearing auth state");
	settings::handle_logout();
}

/// Execute an authenticated Play API request, syncing rotated cookies from
/// `Set-Cookie` headers and performing a one-shot session refresh and retry
/// when the server responds with HTTP 401 or 419.
pub(super) fn send_authenticated<F>(op: &str, mut build_req: F) -> Result<(i32, Vec<u8>)>
where
	F: FnMut() -> Result<Request>,
{
	let resp = build_req()?.send()?;
	sync_response_cookies(&resp);
	let status = resp.status_code();
	let data = resp.get_data()?;

	if status != 401 && status != 419 {
		ensure_ok(op, status, &data)?;
		return Ok((status, data));
	}

	debug_print!(
		"[dlsite-play] {} HTTP {}: attempting session refresh",
		op,
		status
	);

	// Step 1: try lightweight `/api/authorize` refresh first.
	match call_play_authorize()? {
		AuthorizeOutcome::Authorized => {
			let retry_resp = build_req()?.send()?;
			sync_response_cookies(&retry_resp);
			let retry_status = retry_resp.status_code();
			let retry_data = retry_resp.get_data()?;
			if (200..300).contains(&retry_status) {
				return Ok((retry_status, retry_data));
			}
			if retry_status != 401 {
				ensure_ok(op, retry_status, &retry_data)?;
				return Ok((retry_status, retry_data));
			}
			debug_print!(
				"[dlsite-play] {} still HTTP 401 after /api/authorize; trying /login/ SSO recovery",
				op
			);
		}
		AuthorizeOutcome::Unauthenticated => {
			debug_print!(
				"[dlsite-play] /api/authorize unauthenticated for {}; trying /login/ SSO recovery",
				op
			);
		}
		AuthorizeOutcome::OtherError(code) => {
			debug_print!(
				"[dlsite-play] /api/authorize returned HTTP {} for {}; skipping /login/ recovery",
				code,
				op
			);
			ensure_ok(op, status, &data)?;
			return Ok((status, data));
		}
	}

	// Step 2: 401-only recovery via `GET /login/` + `GET /api/authorize`,
	// then retry the original request once.
	let _ = recover_session_via_login()?;
	let final_resp = build_req()?.send()?;
	sync_response_cookies(&final_resp);
	let final_status = final_resp.status_code();
	let final_data = final_resp.get_data()?;

	if (200..300).contains(&final_status) {
		return Ok((final_status, final_data));
	}
	if final_status == 401 {
		handle_unrecoverable_401();
	}
	ensure_ok(op, final_status, &final_data)?;
	Ok((final_status, final_data))
}

/// Execute an unauthenticated Play POST (such as `/api/v3/genres`), syncing
/// `Set-Cookie` headers and retrying once after `/api/authorize` on HTTP 419
/// CSRF mismatch without modifying login state.
pub(super) fn send_public_post<F>(op: &str, mut build_req: F) -> Result<(i32, Vec<u8>)>
where
	F: FnMut() -> Result<Request>,
{
	let resp = build_req()?.send()?;
	sync_response_cookies(&resp);
	let status = resp.status_code();
	let data = resp.get_data()?;

	if status == 419 {
		debug_print!(
			"[dlsite-play] {} HTTP 419: refreshing XSRF-TOKEN via /api/authorize",
			op
		);
		let _ = call_play_authorize();
		let retry_resp = build_req()?.send()?;
		sync_response_cookies(&retry_resp);
		let retry_status = retry_resp.status_code();
		let retry_data = retry_resp.get_data()?;
		ensure_ok(op, retry_status, &retry_data)?;
		return Ok((retry_status, retry_data));
	}

	ensure_ok(op, status, &data)?;
	Ok((status, data))
}

pub(super) fn body_preview(data: &[u8]) -> String {
	match str::from_utf8(data) {
		Ok(s) => {
			let mut it = s.chars();
			let chunk: String = it.by_ref().take(280).collect();
			if it.next().is_some() {
				chunk + "..."
			} else {
				chunk
			}
		}
		Err(_) => format!("<non-utf8 {} bytes>", data.len()),
	}
}

fn log_http_failure(op: &str, status: i32, data: &[u8]) {
	debug_print!(
		"[dlsite-play] {} HTTP {} ({} bytes) {}",
		op,
		status,
		data.len(),
		body_preview(data)
	);
}

pub(super) fn ensure_ok(op: &str, status: i32, data: &[u8]) -> Result<()> {
	if (200..300).contains(&status) {
		return Ok(());
	}
	log_http_failure(op, status, data);
	if status == 401 {
		bail!(
			"{} HTTP 401: session expired, complete web login again.",
			op
		);
	}
	if status == 419 {
		bail!(
			"{} HTTP 419: CSRF token mismatch, complete web login again.",
			op
		);
	}
	bail!("{} HTTP {}: {}", op, status, body_preview(data));
}

#[cfg(test)]
mod tests {
	use super::*;
	use aidoku_test::aidoku_test;

	// -- hex_digit tests --

	#[aidoku_test]
	fn hex_digit_digits() {
		assert_eq!(hex_digit(b'0'), Some(0));
		assert_eq!(hex_digit(b'5'), Some(5));
		assert_eq!(hex_digit(b'9'), Some(9));
	}

	#[aidoku_test]
	fn hex_digit_lowercase() {
		assert_eq!(hex_digit(b'a'), Some(10));
		assert_eq!(hex_digit(b'f'), Some(15));
	}

	#[aidoku_test]
	fn hex_digit_uppercase() {
		assert_eq!(hex_digit(b'A'), Some(10));
		assert_eq!(hex_digit(b'F'), Some(15));
	}

	#[aidoku_test]
	fn hex_digit_invalid() {
		assert_eq!(hex_digit(b'g'), None);
		assert_eq!(hex_digit(b'G'), None);
		assert_eq!(hex_digit(b' '), None);
		assert_eq!(hex_digit(b'%'), None);
	}

	// -- percent_decode_cookie_value tests --

	#[aidoku_test]
	fn percent_decode_plain_string() {
		assert_eq!(percent_decode_cookie_value("hello"), "hello");
	}

	#[aidoku_test]
	fn percent_decode_encoded_chars() {
		assert_eq!(percent_decode_cookie_value("hello%20world"), "hello world");
		assert_eq!(percent_decode_cookie_value("%2F"), "/");
		assert_eq!(percent_decode_cookie_value("%3D"), "=");
	}

	#[aidoku_test]
	fn percent_decode_multiple_encoded() {
		assert_eq!(percent_decode_cookie_value("a%20b%20c"), "a b c");
	}

	#[aidoku_test]
	fn percent_decode_incomplete_sequence() {
		// Incomplete percent sequence should be passed through
		assert_eq!(percent_decode_cookie_value("abc%2"), "abc%2");
		assert_eq!(percent_decode_cookie_value("abc%"), "abc%");
	}

	#[aidoku_test]
	fn percent_decode_invalid_hex() {
		// Invalid hex chars after % should be passed through
		assert_eq!(percent_decode_cookie_value("%ZZ"), "%ZZ");
	}

	// -- xsrf_token_for_header tests --

	#[aidoku_test]
	fn xsrf_token_found() {
		let header = "XSRF-TOKEN=abc123; play_session=xyz";
		assert_eq!(xsrf_token_for_header(header), Some("abc123".into()));
	}

	#[aidoku_test]
	fn xsrf_token_encoded() {
		let header = "XSRF-TOKEN=abc%3D123; other=val";
		assert_eq!(xsrf_token_for_header(header), Some("abc=123".into()));
	}

	#[aidoku_test]
	fn xsrf_token_missing() {
		let header = "play_session=xyz; other=abc";
		assert_eq!(xsrf_token_for_header(header), None);
	}

	#[aidoku_test]
	fn xsrf_token_case_insensitive() {
		let header = "xsrf-token=mytoken; other=val";
		assert_eq!(xsrf_token_for_header(header), Some("mytoken".into()));
	}

	// -- Set-Cookie splitting & extraction tests --

	#[aidoku_test]
	fn set_cookie_single_with_expires_comma() {
		let header = "XSRF-TOKEN=eyJpdiI6IjEyMyJ9%3D; expires=Tue, 22 Dec 2026 04:37:28 GMT; Max-Age=7200; path=/; samesite=lax";
		assert_eq!(
			extract_set_cookie_xsrf_token(header),
			Some("eyJpdiI6IjEyMyJ9=".into())
		);
	}

	#[aidoku_test]
	fn set_cookie_joined_multiple_with_expires_commas() {
		let header = "play_session=plainSessionId123456; expires=Tue, 22 Dec 2026 04:37:28 GMT; Max-Age=7200; path=/; httponly; samesite=lax, XSRF-TOKEN=abc%2Bdef%2F123%3D%3D; expires=Tue, 22 Dec 2026 04:37:28 GMT; Max-Age=7200; path=/; domain=.dlsite.com";
		assert_eq!(
			extract_set_cookie_xsrf_token(header),
			Some("abc+def/123==".into())
		);
		assert_eq!(
			extract_set_cookie_value(header, "play_session"),
			Some("plainSessionId123456".into())
		);
	}

	#[aidoku_test]
	fn set_cookie_expires_as_last_attribute_before_next_cookie() {
		let header = "locale=en-us; Expires=Tue, 22 Dec 2026 04:37:28 GMT, XSRF-TOKEN=fresh%3Dtoken; Path=/, play_session=sess42; Expires=Wed, 23 Dec 2026 04:37:28 GMT";
		let parts = split_set_cookie_header(header);
		assert_eq!(parts.len(), 3);
		assert_eq!(
			extract_set_cookie_xsrf_token(header),
			Some("fresh=token".into())
		);
		assert_eq!(
			extract_set_cookie_value(header, "play_session"),
			Some("sess42".into())
		);
	}

	#[aidoku_test]
	fn set_cookie_skips_deleted_and_uses_latest_value() {
		let header = "XSRF-TOKEN=deleted; expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; path=/, XSRF-TOKEN=rotated%3Dval; expires=Tue, 22 Dec 2026 04:37:28 GMT; Max-Age=7200; path=/";
		assert_eq!(
			extract_set_cookie_xsrf_token(header),
			Some("rotated=val".into())
		);
	}

	#[aidoku_test]
	fn set_cookie_deletion_only_returns_none() {
		let header = "XSRF-TOKEN=deleted; expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; path=/";
		assert_eq!(extract_set_cookie_xsrf_token(header), None);
	}

	#[aidoku_test]
	fn set_cookie_case_insensitive_and_base64_equals() {
		let header = "other=\"a, b=c\"; Path=/, xsrf-token=abc==; expires=Mon, 21 Dec 2026 00:00:00 GMT; Path=/";
		assert_eq!(extract_set_cookie_xsrf_token(header), Some("abc==".into()));
	}

	// -- classify_authorize_response tests --

	#[aidoku_test]
	fn classify_authorize_ok() {
		assert_eq!(
			classify_authorize_response(
				200,
				Some("application/json"),
				Some("play_session=plain123; Path=/"),
				b"{}"
			),
			AuthorizeOutcome::Authorized
		);
		assert_eq!(
			classify_authorize_response(204, None, None, b""),
			AuthorizeOutcome::Authorized
		);
	}

	#[aidoku_test]
	fn classify_authorize_401_419_and_redirect() {
		assert_eq!(
			classify_authorize_response(401, Some("application/json"), None, b""),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(419, Some("application/json"), None, b""),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(302, None, None, b""),
			AuthorizeOutcome::Unauthenticated
		);
	}

	#[aidoku_test]
	fn classify_authorize_html_login_page_is_unauthenticated() {
		assert_eq!(
			classify_authorize_response(
				200,
				Some("text/html; charset=UTF-8"),
				None,
				b"<!DOCTYPE html><html></html>"
			),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(200, None, None, b"  <html>login</html>"),
			AuthorizeOutcome::Unauthenticated
		);
	}

	#[aidoku_test]
	fn classify_authorize_encrypted_session_is_unauthenticated() {
		assert_eq!(
			classify_authorize_response(
				200,
				Some("application/json"),
				Some("play_session=eyJpdiI6IjEyMyJ9; expires=Tue, 22 Dec 2026 04:37:28 GMT; Path=/"),
				b"{}"
			),
			AuthorizeOutcome::Unauthenticated
		);
	}

	#[aidoku_test]
	fn classify_authorize_server_error_is_other() {
		assert_eq!(
			classify_authorize_response(503, Some("text/plain"), None, b"unavailable"),
			AuthorizeOutcome::OtherError(503)
		);
	}

	// -- accept_for_url tests --

	#[aidoku_test]
	fn accept_for_api_v3_url() {
		assert_eq!(
			accept_for_url("https://play.dlsite.com/api/v3/content/sales"),
			"application/json"
		);
	}

	#[aidoku_test]
	fn accept_for_api_url() {
		assert_eq!(
			accept_for_url("https://play.dlsite.com/api/authorize"),
			"application/json"
		);
	}

	#[aidoku_test]
	fn accept_for_non_api_url() {
		assert_eq!(
			accept_for_url("https://play.dlsite.com/work/RJ123/view"),
			"*/*"
		);
	}
}
