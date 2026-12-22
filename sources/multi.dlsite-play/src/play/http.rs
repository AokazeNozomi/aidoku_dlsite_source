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

pub(super) fn strip_cookie_quotes(value: &str) -> &str {
	let trimmed = value.trim();
	trimmed
		.strip_prefix('"')
		.and_then(|s| s.strip_suffix('"'))
		.unwrap_or(trimmed)
		.trim()
}

pub(super) fn xsrf_token_for_header(cookie_header: &str) -> Option<String> {
	for part in cookie_header.split(';') {
		let p = part.trim();
		let Some((name, value)) = p.split_once('=') else {
			continue;
		};
		if name.trim().eq_ignore_ascii_case("XSRF-TOKEN") {
			let unquoted = strip_cookie_quotes(value);
			if !unquoted.is_empty() {
				let decoded = percent_decode_cookie_value(unquoted);
				return settings::sanitize_header_token(&decoded);
			}
		}
	}
	None
}

pub(super) use dlsite_common::api::validate_workno;

/// Validate that a URL uses HTTPS on an allowlisted DLsite domain
/// (`*.dlsite.com` or `*.dlsite.jp`) with no userinfo, non-443 ports, or
/// control/whitespace characters.
pub(super) fn validate_dlsite_https_url(url: &str) -> Result<()> {
	if url.bytes().any(|b| b <= 0x20 || b == 0x7f) {
		bail!("Invalid DLsite URL");
	}
	let Some(rest) = url.strip_prefix("https://") else {
		bail!("DLsite URL must use HTTPS");
	};
	let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
	if authority.is_empty() || authority.contains('@') {
		bail!("Invalid DLsite URL host");
	}
	let host = match authority.split_once(':') {
		Some((h, port)) => {
			if port != "443" {
				bail!("Unexpected port in DLsite URL");
			}
			h
		}
		None => authority,
	};
	if host.is_empty()
		|| host.starts_with('.')
		|| host.ends_with('.')
		|| host.contains("..")
		|| !host
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
	{
		bail!("Invalid DLsite URL host");
	}
	let lower = host.to_ascii_lowercase();
	let allowed = lower == "dlsite.com"
		|| lower == "dlsite.jp"
		|| lower.ends_with(".dlsite.com")
		|| lower.ends_with(".dlsite.jp");
	if !allowed {
		bail!("Untrusted DLsite URL host");
	}
	Ok(())
}

/// Validate a download-token base URL: must be a valid DLsite HTTPS URL
/// ending with `/` and containing no query string or fragment so appended
/// paths (`ziptree.json`, `optimized/...`) remain confined to the signed prefix.
pub(super) fn validate_download_token_url(url: &str) -> Result<()> {
	validate_dlsite_https_url(url)?;
	if !url.ends_with('/') || url.contains('?') || url.contains('#') {
		bail!("Invalid download token base URL");
	}
	Ok(())
}

/// Validate a single `optimized_name` filename segment before appending it to
/// `{token.url}optimized/`. Rejects traversal, path separators, query/fragment
/// delimiters, and non-printable/non-ASCII bytes.
pub(super) fn validate_optimized_name(name: &str) -> Result<()> {
	if name.is_empty()
		|| name.len() > 255
		|| name == "."
		|| name == ".."
		|| name.contains("..")
		|| !name.bytes().all(|b| {
			b > 0x20 && b < 0x7f && !matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%')
		})
	{
		bail!("Invalid optimized asset name");
	}
	Ok(())
}

/// Returns true only for `https://play.dlsite.com/...` URLs.
pub(super) fn is_play_origin_url(url: &str) -> bool {
	let Some(rest) = url.strip_prefix("https://") else {
		return false;
	};
	let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
	authority.eq_ignore_ascii_case("play.dlsite.com")
}

/// Returns true for protected DLsite Play origins (`play.dlsite.com`,
/// `play.dl.dlsite.com`, and subdomains `*.play.dlsite.com` / `*.dl.dlsite.com`)
/// so purchased page image requests fail closed after logout while public
/// `img.dlsite.jp` covers still load.
pub(crate) fn is_play_protected_url(url: &str) -> bool {
	let Some(rest) = url.strip_prefix("https://") else {
		return false;
	};
	let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
	let host = authority
		.split_once(':')
		.map(|(h, _)| h)
		.unwrap_or(authority)
		.to_ascii_lowercase();
	host == "play.dlsite.com"
		|| host == "play.dl.dlsite.com"
		|| host.ends_with(".play.dlsite.com")
		|| host.ends_with(".dl.dlsite.com")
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

/// Detect clearly-expired `Expires=` dates (e.g. `Thu, 01 Jan 1970 00:00:00 GMT`)
/// used by servers to delete cookies without `Max-Age=0`.
fn is_clearly_expired_date(expires_val: &str) -> bool {
	for token in expires_val.split(|c: char| !c.is_ascii_digit()) {
		if token.len() == 4
			&& let Ok(year) = token.parse::<u16>()
			&& (1970..2000).contains(&year)
		{
			return true;
		}
	}
	false
}

/// Verify optional `Domain` and `Path` attributes on a `Set-Cookie` entry
/// apply to `play.dlsite.com/` (rejecting e.g. `Domain=login.dlsite.com` or
/// `Path=/login`).
fn matches_play_cookie_scope(attrs: &[&str]) -> bool {
	for attr in attrs {
		let Some((k, v)) = attr.trim().split_once('=') else {
			continue;
		};
		let key = k.trim();
		let val = v.trim();
		if key.eq_ignore_ascii_case("domain") {
			let d = val.trim_start_matches('.').to_ascii_lowercase();
			if d != "play.dlsite.com" && d != "dlsite.com" {
				return false;
			}
		} else if key.eq_ignore_ascii_case("path") && val != "/" {
			return false;
		}
	}
	true
}

/// Extract the last non-deleted unquoted raw value for `target_name` from a
/// (potentially comma-joined) `Set-Cookie` header.
///
/// When `require_play_scope` is true, entries with a `Domain` outside
/// `play.dlsite.com` / `.dlsite.com` or a non-root `Path` are ignored.
/// Any matching deletion (`Max-Age <= 0`, empty/`deleted` value, or past
/// `Expires`) clears any earlier match in the same header.
pub(super) fn extract_set_cookie_value_scoped(
	set_cookie_header: &str,
	target_name: &str,
	require_play_scope: bool,
) -> Option<String> {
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

		let attrs: Vec<&str> = parts.collect();
		if require_play_scope && !matches_play_cookie_scope(&attrs) {
			continue;
		}

		let is_deleted_attr = attrs.iter().any(|attr| {
			attr.trim().split_once('=').is_some_and(|(k, v)| {
				let k = k.trim();
				let v = v.trim();
				(k.eq_ignore_ascii_case("max-age") && v.parse::<i64>().is_ok_and(|n| n <= 0))
					|| (k.eq_ignore_ascii_case("expires") && is_clearly_expired_date(v))
			})
		});

		let value = strip_cookie_quotes(raw_value);
		if is_deleted_attr || value.is_empty() || value.eq_ignore_ascii_case("deleted") {
			found = None;
			continue;
		}
		found = Some(String::from(value));
	}

	found
}

pub(super) fn extract_set_cookie_value(
	set_cookie_header: &str,
	target_name: &str,
) -> Option<String> {
	extract_set_cookie_value_scoped(set_cookie_header, target_name, true)
}

/// Extract, URL-decode, and validate the rotated `XSRF-TOKEN` cookie value
/// from a (potentially comma-joined) `Set-Cookie` response header.
pub(super) fn extract_set_cookie_xsrf_token(set_cookie_header: &str) -> Option<String> {
	extract_set_cookie_value(set_cookie_header, "XSRF-TOKEN")
		.map(|v| percent_decode_cookie_value(&v))
		.and_then(|decoded| settings::sanitize_header_token(&decoded))
}

fn response_set_cookie_header(resp: &Response) -> Option<String> {
	resp.get_header("Set-Cookie")
		.or_else(|| resp.get_header("set-cookie"))
}

fn response_content_type(resp: &Response) -> Option<String> {
	resp.get_header("Content-Type")
		.or_else(|| resp.get_header("content-type"))
}

fn is_html_or_xml_content_type(content_type: Option<&str>) -> bool {
	content_type.is_some_and(|ct| {
		let lower = ct.to_ascii_lowercase();
		lower.contains("html") || lower.contains("xml")
	})
}

fn is_html_like_body(body: &[u8]) -> bool {
	let Ok(text) = str::from_utf8(body) else {
		return false;
	};
	let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
	trimmed.starts_with('<')
}

/// Persist rotated `XSRF-TOKEN` and hashed `play_session` values from Play
/// API response `Set-Cookie` headers so `X-XSRF-TOKEN` stays in sync with
/// `HTTPCookieStorage.shared`.
///
/// Only syncs while logged in, for `https://play.dlsite.com/...` requests
/// whose response is not an HTML/XML login redirect page, and only for cookies
/// whose `Domain`/`Path` match `play.dlsite.com/`.
pub(super) fn sync_response_cookies(resp: &Response, request_url: &str, body: &[u8]) {
	if !settings::is_logged_in() || !is_play_origin_url(request_url) {
		return;
	}
	let content_type = response_content_type(resp);
	if is_html_or_xml_content_type(content_type.as_deref()) || is_html_like_body(body) {
		return;
	}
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
			"[dlsite-play] synced play_session fingerprint from Set-Cookie ({} chars)",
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

/// Optimized page and cover images: browser UA + `Referer` (not aiohttp).
/// Validates HTTPS + allowlisted DLsite host to prevent SSRF or downgrade.
pub(crate) fn play_image_get(url: &str) -> Result<Request> {
	validate_dlsite_https_url(url)?;
	debug_print!("[dlsite-play] → GET {} (image)", url);
	let req = Request::get(url)?
		.header("User-Agent", PLAY_IMAGE_USER_AGENT)
		.header("Referer", PLAY_REFERER)
		.header("Accept", "image/webp,image/apng,image/*,*/*;q=0.8");
	Ok(req)
}

/// Build a POST request.  `X-XSRF-TOKEN` header is read from the latest
/// synced `xsrf_token` setting (migrating and scrubbing any legacy v4
/// `web_cookies` snapshot on first use).  Cookie header is left to Aidoku's
/// runtime.
pub(super) fn play_post_json(url: &str, body: &[u8]) -> Result<Request> {
	settings::migrate_legacy_web_cookies(xsrf_token_for_header);
	let xsrf = settings::get_xsrf_token();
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
	if is_html_or_xml_content_type(content_type) {
		return AuthorizeOutcome::Unauthenticated;
	}
	if let Some(sc) = set_cookie
		&& let Some(ps) = extract_set_cookie_value(sc, "play_session")
		&& ps.starts_with("eyJ")
	{
		return AuthorizeOutcome::Unauthenticated;
	}
	// Fail closed on non-empty, non-JSON bodies (catches redirected login HTML,
	// UTF-8 BOM-prefixed HTML, XHTML, or unexpected plain-text error pages).
	if !body.is_empty() {
		let Ok(text) = str::from_utf8(body) else {
			return AuthorizeOutcome::Unauthenticated;
		};
		let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
		if !trimmed.is_empty() && !trimmed.starts_with('{') && !trimmed.starts_with('[') {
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
	let content_type = response_content_type(&resp);
	let set_cookie = response_set_cookie_header(&resp);
	let body = resp.get_data().unwrap_or_default();
	let outcome = classify_authorize_response(
		status,
		content_type.as_deref(),
		set_cookie.as_deref(),
		&body,
	);
	if outcome == AuthorizeOutcome::Authorized {
		sync_response_cookies(&resp, PLAY_AUTHORIZE_URL, &body);
	}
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
/// triggers server-side session regeneration. Do not sync `Set-Cookie` from
/// `/login/` directly because it may redirect to `login.dlsite.com` (a
/// separate Laravel app with its own `XSRF-TOKEN`); `call_play_authorize()`
/// syncs `play.dlsite.com` cookies once authorized.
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
	debug_print!("[dlsite-play] /login/ recovery HTTP {}", login_status);
	call_play_authorize()
}

fn handle_unrecoverable_401() {
	debug_print!(
		"[dlsite-play] session refresh failed; recording expired session and clearing auth state"
	);
	settings::handle_logout();
}

/// Execute an authenticated Play API request, failing closed if logged out,
/// syncing rotated `play.dlsite.com` cookies from `Set-Cookie` headers, and
/// performing a one-shot session refresh and retry on HTTP 401 or 419.
pub(super) fn send_authenticated<F>(
	op: &str,
	request_url: &str,
	mut build_req: F,
) -> Result<(i32, Vec<u8>)>
where
	F: FnMut() -> Result<Request>,
{
	if !settings::is_logged_in() {
		settings::scrub_legacy_state_if_logged_out();
		bail!("Not logged in. Log in from the source settings to access DLsite Play.");
	}
	settings::migrate_legacy_web_cookies(xsrf_token_for_header);

	let resp = build_req()?.send()?;
	let status = resp.status_code();
	let data = resp.get_data()?;
	sync_response_cookies(&resp, request_url, &data);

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
			let retry_status = retry_resp.status_code();
			let retry_data = retry_resp.get_data()?;
			sync_response_cookies(&retry_resp, request_url, &retry_data);
			if (200..300).contains(&retry_status) {
				return Ok((retry_status, retry_data));
			}
			if retry_status != 401 && retry_status != 419 {
				ensure_ok(op, retry_status, &retry_data)?;
				return Ok((retry_status, retry_data));
			}
			debug_print!(
				"[dlsite-play] {} still HTTP {} after /api/authorize; trying /login/ SSO recovery",
				op,
				retry_status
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

	// Step 2: 401/419 recovery via `GET /login/` + `GET /api/authorize`,
	// retrying the original request only if re-authorization succeeded.
	match recover_session_via_login()? {
		AuthorizeOutcome::Authorized => {
			let final_resp = build_req()?.send()?;
			let final_status = final_resp.status_code();
			let final_data = final_resp.get_data()?;
			sync_response_cookies(&final_resp, request_url, &final_data);

			if (200..300).contains(&final_status) {
				return Ok((final_status, final_data));
			}
			if final_status == 401 || final_status == 419 {
				handle_unrecoverable_401();
			}
			ensure_ok(op, final_status, &final_data)?;
			Ok((final_status, final_data))
		}
		AuthorizeOutcome::Unauthenticated => {
			handle_unrecoverable_401();
			ensure_ok(op, status, &data)?;
			Ok((status, data))
		}
		AuthorizeOutcome::OtherError(code) => {
			debug_print!(
				"[dlsite-play] /login/ recovery authorize returned HTTP {} for {}; keeping login state",
				code,
				op
			);
			ensure_ok(op, status, &data)?;
			Ok((status, data))
		}
	}
}

/// Execute an unauthenticated Play POST (such as `/api/v3/genres`), syncing
/// `Set-Cookie` headers when logged in and retrying once after
/// `/api/authorize` on HTTP 419 CSRF mismatch without modifying login state.
pub(super) fn send_public_post<F>(
	op: &str,
	request_url: &str,
	mut build_req: F,
) -> Result<(i32, Vec<u8>)>
where
	F: FnMut() -> Result<Request>,
{
	let resp = build_req()?.send()?;
	let status = resp.status_code();
	let data = resp.get_data()?;
	sync_response_cookies(&resp, request_url, &data);

	if status == 419 {
		debug_print!(
			"[dlsite-play] {} HTTP 419: refreshing XSRF-TOKEN via /api/authorize",
			op
		);
		let _ = call_play_authorize();
		let retry_resp = build_req()?.send()?;
		let retry_status = retry_resp.status_code();
		let retry_data = retry_resp.get_data()?;
		sync_response_cookies(&retry_resp, request_url, &retry_data);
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

	#[aidoku_test]
	fn xsrf_token_rejects_control_characters() {
		assert_eq!(xsrf_token_for_header("XSRF-TOKEN=abc%0D%0AEvil:1"), None);
		assert_eq!(xsrf_token_for_header("XSRF-TOKEN=abc%00def"), None);
		assert_eq!(
			extract_set_cookie_xsrf_token("XSRF-TOKEN=bad%0AHeader; Path=/"),
			None
		);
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
	fn set_cookie_deletion_clears_earlier_value_and_past_expires() {
		let header = "XSRF-TOKEN=oldval; path=/, XSRF-TOKEN=deleted; Max-Age=0; path=/";
		assert_eq!(extract_set_cookie_xsrf_token(header), None);

		let past_expires =
			"XSRF-TOKEN=stale; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/";
		assert_eq!(extract_set_cookie_xsrf_token(past_expires), None);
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

	#[aidoku_test]
	fn set_cookie_respects_play_domain_and_path_scope() {
		let wrong_domain = "XSRF-TOKEN=loginToken; Domain=login.dlsite.com; Path=/";
		assert_eq!(extract_set_cookie_xsrf_token(wrong_domain), None);

		let wrong_path = "XSRF-TOKEN=scopedToken; Domain=play.dlsite.com; Path=/login";
		assert_eq!(extract_set_cookie_xsrf_token(wrong_path), None);

		let valid_domain = "XSRF-TOKEN=playToken; Domain=.play.dlsite.com; Path=/";
		assert_eq!(
			extract_set_cookie_xsrf_token(valid_domain),
			Some("playToken".into())
		);
	}

	// -- URL & workno validation tests --

	#[aidoku_test]
	fn validate_download_token_url_enforces_https_dlsite_host_and_prefix() {
		assert!(validate_download_token_url("https://play.dl.dlsite.com/content/123/").is_ok());
		assert!(validate_download_token_url("https://cdn.dlsite.jp/files/abc/").is_ok());
		assert!(validate_download_token_url("http://play.dl.dlsite.com/content/123/").is_err());
		assert!(validate_download_token_url("https://evil.example.com/").is_err());
		assert!(validate_download_token_url("https://dlsite.com.evil.com/").is_err());
		assert!(validate_download_token_url("https://dlsite.com@evil.com/").is_err());
		assert!(validate_download_token_url("https://play.dlsite.com:8443/").is_err());
		// Must end with '/' and contain no query or fragment.
		assert!(validate_download_token_url("https://play.dl.dlsite.com").is_err());
		assert!(validate_download_token_url("https://play.dl.dlsite.com/content/123").is_err());
		assert!(validate_download_token_url("https://play.dl.dlsite.com/content/?a=1/").is_err());
		assert!(validate_download_token_url("https://play.dl.dlsite.com/content/#x/").is_err());
	}

	#[aidoku_test]
	fn play_image_get_rejects_untrusted_or_http_urls() {
		assert!(play_image_get("https://img.dlsite.jp/modpub/images2/work/RJ1.jpg").is_ok());
		assert!(play_image_get("http://img.dlsite.jp/modpub/images2/work/RJ1.jpg").is_err());
		assert!(play_image_get("https://attacker.example.com/img.jpg").is_err());
		assert!(play_image_get("https://img.dlsite.jp@attacker.example.com/a.jpg").is_err());
	}

	#[aidoku_test]
	fn is_play_protected_url_distinguishes_play_cdn_from_public_covers() {
		assert!(is_play_protected_url("https://play.dl.dlsite.com/dl/optimized/p1.webp"));
		assert!(is_play_protected_url("https://play.dlsite.com/api/v3/content/sales"));
		assert!(is_play_protected_url("https://edge.dl.dlsite.com/dl/p1.webp"));
		assert!(!is_play_protected_url("https://img.dlsite.jp/modpub/images2/work/RJ1.jpg"));
		assert!(!is_play_protected_url("https://www.dlsite.com/maniax/"));
	}

	#[aidoku_test]
	fn validate_optimized_name_rejects_traversal_and_special_chars() {
		assert!(validate_optimized_name("abcde1234567.webp").is_ok());
		assert!(validate_optimized_name("").is_err());
		assert!(validate_optimized_name("../../api/v3/content/sales").is_err());
		assert!(validate_optimized_name("a/b.webp").is_err());
		assert!(validate_optimized_name("a\\b.webp").is_err());
		assert!(validate_optimized_name("a.webp?foo=1").is_err());
		assert!(validate_optimized_name("a.webp#frag").is_err());
		assert!(validate_optimized_name("a%2Fb.webp").is_err());
	}

	#[aidoku_test]
	fn migrate_legacy_web_cookies_extracts_and_scrubs_plaintext() {
		settings::clear_auth_state();
		settings::clear_rejected_play_sessions();
		dlsite_common::settings::set_web_cookies(
			"XSRF-TOKEN=legacyTok%3D; play_session=legacyPlainSession42",
		);
		settings::migrate_legacy_web_cookies(xsrf_token_for_header);
		assert_eq!(settings::get_web_cookies(), None);
		assert_eq!(settings::get_xsrf_token(), Some("legacyTok=".into()));
		assert_eq!(
			settings::get_current_play_session(),
			Some(settings::play_session_fingerprint("legacyPlainSession42"))
		);
		settings::clear_auth_state();
	}

	#[aidoku_test]
	fn validate_workno_rejects_injection_characters() {
		assert!(validate_workno("RJ123456").is_ok());
		assert!(validate_workno("BJ01006082").is_ok());
		assert!(validate_workno("").is_err());
		assert!(validate_workno("RJ123&extra=1").is_err());
		assert!(validate_workno("RJ123\",\"evil\":1").is_err());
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
	fn classify_authorize_html_xhtml_bom_and_non_json_are_unauthenticated() {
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
			classify_authorize_response(200, Some("application/xhtml+xml"), None, b""),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(200, None, None, "\u{FEFF}<Html>login</Html>".as_bytes()),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(200, Some("text/plain"), None, b"Please login"),
			AuthorizeOutcome::Unauthenticated
		);
	}

	#[aidoku_test]
	fn classify_authorize_encrypted_session_including_quoted_is_unauthenticated() {
		assert_eq!(
			classify_authorize_response(
				200,
				Some("application/json"),
				Some("play_session=eyJpdiI6IjEyMyJ9; expires=Tue, 22 Dec 2026 04:37:28 GMT; Path=/"),
				b"{}"
			),
			AuthorizeOutcome::Unauthenticated
		);
		assert_eq!(
			classify_authorize_response(
				200,
				Some("application/json"),
				Some("play_session=\"eyJpdiI6IjEyMyJ9\"; Path=/"),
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

	// -- SHA-256 fingerprint tests --

	#[aidoku_test]
	fn sha256_matches_nist_vectors() {
		assert_eq!(
			settings::sha256_hex(b""),
			"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
		);
		assert_eq!(
			settings::sha256_hex(b"abc"),
			"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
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
