use aidoku::{
	alloc::{String, Vec, collections::BTreeMap, format},
	imports::defaults::{DefaultValue, defaults_get, defaults_set},
};

// ---------------------------------------------------------------------------
// Enums for select settings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Language {
	English = 0,
	Japanese = 1,
	ChineseSimplified = 2,
	ChineseTraditional = 3,
	Korean = 4,
	Spanish = 5,
	German = 6,
	French = 7,
	Italian = 8,
	Portuguese = 9,
	Indonesian = 10,
	Vietnamese = 11,
	Thai = 12,
	Swedish = 13,
}

impl Language {
	pub fn locale_code(self) -> &'static str {
		match self {
			Self::English => "en_US",
			Self::Japanese => "ja_JP",
			Self::ChineseSimplified => "zh_CN",
			Self::ChineseTraditional => "zh_TW",
			Self::Korean => "ko_KR",
			Self::Spanish => "es_ES",
			Self::German => "de_DE",
			Self::French => "fr_FR",
			Self::Italian => "it_IT",
			Self::Portuguese => "pt_BR",
			Self::Indonesian => "id_ID",
			Self::Vietnamese => "vi_VN",
			Self::Thai => "th_TH",
			Self::Swedish => "sv_SE",
		}
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortOption {
	RecentlyOpened = 0,
	PurchaseDate = 1,
	ReleaseDate = 2,
	WriterCircle = 3,
	Title = 4,
}

impl SortOption {
	pub fn from_index(index: i32) -> Self {
		match index {
			1 => Self::PurchaseDate,
			2 => Self::ReleaseDate,
			3 => Self::WriterCircle,
			4 => Self::Title,
			_ => Self::RecentlyOpened,
		}
	}
}

// ---------------------------------------------------------------------------
// Settings getters
// ---------------------------------------------------------------------------

const PREFERRED_LANGUAGE_KEY: &str = "preferred_language";
const SERIES_PREFIX_KEY: &str = "series_prefix";
const CACHED_WORKNOS_KEY: &str = "cached_worknos";
const SALES_FETCHED_AT_KEY: &str = "sales_fetched_at_unix";

pub fn get_preferred_language() -> Language {
	match defaults_get::<String>(PREFERRED_LANGUAGE_KEY).as_deref() {
		Some("Japanese") => Language::Japanese,
		Some("Chinese (Simplified)") => Language::ChineseSimplified,
		Some("Chinese (Traditional)") => Language::ChineseTraditional,
		Some("Korean") => Language::Korean,
		Some("Spanish") => Language::Spanish,
		Some("German") => Language::German,
		Some("French") => Language::French,
		Some("Italian") => Language::Italian,
		Some("Portuguese (Brazil)") => Language::Portuguese,
		Some("Indonesian") => Language::Indonesian,
		Some("Vietnamese") => Language::Vietnamese,
		Some("Thai") => Language::Thai,
		Some("Swedish") => Language::Swedish,
		_ => Language::English,
	}
}

pub fn show_series_prefix() -> bool {
	defaults_get::<bool>(SERIES_PREFIX_KEY).unwrap_or(false)
}

pub use dlsite_common::settings::{
	clear_web_cookies, get_web_cookies, is_logged_in, set_logged_in,
};

const XSRF_TOKEN_KEY: &str = "xsrf_token";
const CURRENT_PLAY_SESSION_KEY: &str = "current_play_session";
const WEBVIEW_PLAY_SESSION_KEY: &str = "webview_play_session";
const REJECTED_PLAY_SESSIONS_KEY: &str = "rejected_play_sessions";
const MAX_REJECTED_PLAY_SESSIONS: usize = 8;
const SHA256_PREFIX: &str = "sha256:";

/// Clear a string defaults key cleanly on both iOS (`Null` removes the key)
/// and runtimes where `DefaultValue::Null` is ignored (empty string acts as absent).
fn clear_string_default(key: &str) {
	defaults_set(key, DefaultValue::String(String::new()));
	defaults_set(key, DefaultValue::Null);
}

fn clear_string_array_default(key: &str) {
	defaults_set(key, DefaultValue::StringArray(Vec::new()));
	defaults_set(key, DefaultValue::Null);
}

/// Reject empty tokens or tokens containing ASCII control bytes (`\r`, `\n`, `\0`, etc.)
/// so untrusted cookie values can never inject or corrupt HTTP headers.
pub fn sanitize_header_token(token: &str) -> Option<String> {
	let trimmed = token.trim();
	if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
		return None;
	}
	Some(String::from(trimmed))
}

/// Pure `no_std` SHA-256 (FIPS 180-4) returning lowercase hex.
/// Used to fingerprint `play_session` values without persisting raw bearer
/// credentials in unencrypted `UserDefaults`.
pub fn sha256_hex(input: &[u8]) -> String {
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

	let bit_len = (input.len() as u64).wrapping_mul(8);
	let mut padded = Vec::with_capacity(input.len() + 72);
	padded.extend_from_slice(input);
	padded.push(0x80);
	while (padded.len() % 64) != 56 {
		padded.push(0);
	}
	padded.extend_from_slice(&bit_len.to_be_bytes());

	for chunk in padded.chunks_exact(64) {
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

		h[0] = h[0].wrapping_add(a);
		h[1] = h[1].wrapping_add(b);
		h[2] = h[2].wrapping_add(c);
		h[3] = h[3].wrapping_add(d);
		h[4] = h[4].wrapping_add(e);
		h[5] = h[5].wrapping_add(f);
		h[6] = h[6].wrapping_add(g);
		h[7] = h[7].wrapping_add(hh);
	}

	const HEX: &[u8; 16] = b"0123456789abcdef";
	let mut out = String::with_capacity(64);
	for word in h {
		for byte in word.to_be_bytes() {
			out.push(HEX[(byte >> 4) as usize] as char);
			out.push(HEX[(byte & 0x0f) as usize] as char);
		}
	}
	out
}

/// Convert a raw `play_session` value into its stored digest form.
/// Already-hashed values (`"sha256:<64-hex>"`) are preserved as-is.
pub fn play_session_fingerprint(session: &str) -> String {
	let trimmed = session.trim();
	if let Some(hex) = trimmed.strip_prefix(SHA256_PREFIX)
		&& hex.len() == 64
		&& hex.bytes().all(|b| b.is_ascii_hexdigit())
	{
		return String::from(trimmed);
	}
	format!("{}{}", SHA256_PREFIX, sha256_hex(trimmed.as_bytes()))
}

/// Store the latest URL-decoded `XSRF-TOKEN` value for `X-XSRF-TOKEN` headers.
pub fn set_xsrf_token(token: &str) {
	if let Some(clean) = sanitize_header_token(token) {
		defaults_set(XSRF_TOKEN_KEY, DefaultValue::String(clean));
	} else {
		clear_xsrf_token();
	}
}

pub fn get_xsrf_token() -> Option<String> {
	defaults_get::<String>(XSRF_TOKEN_KEY).and_then(|s| sanitize_header_token(&s))
}

pub fn clear_xsrf_token() {
	clear_string_default(XSRF_TOKEN_KEY);
}

/// Track a SHA-256 fingerprint of the currently active `play_session` so it
/// can be rejected on re-login if it expires or the user logs out, without
/// persisting the raw bearer token in `UserDefaults`.
pub fn set_current_play_session(session: &str) {
	let trimmed = session.trim();
	if trimmed.is_empty() || trimmed.starts_with("eyJ") {
		clear_current_play_session();
	} else {
		defaults_set(
			CURRENT_PLAY_SESSION_KEY,
			DefaultValue::String(play_session_fingerprint(trimmed)),
		);
	}
}

pub fn get_current_play_session() -> Option<String> {
	defaults_get::<String>(CURRENT_PLAY_SESSION_KEY).filter(|s| !s.is_empty())
}

pub fn clear_current_play_session() {
	clear_string_default(CURRENT_PLAY_SESSION_KEY);
}

/// Track a SHA-256 fingerprint of the `play_session` originally captured from
/// `WKWebView` login. Unlike `current_play_session`, this is never overwritten
/// by `URLSession` `Set-Cookie` rotations, so if `WKWebsiteDataStore.default()`
/// still holds the original WebView cookie on re-login after rotation+expiry,
/// it is still rejected.
pub fn set_webview_play_session(session: &str) {
	let trimmed = session.trim();
	if trimmed.is_empty() || trimmed.starts_with("eyJ") {
		clear_webview_play_session();
	} else {
		defaults_set(
			WEBVIEW_PLAY_SESSION_KEY,
			DefaultValue::String(play_session_fingerprint(trimmed)),
		);
	}
}

pub fn get_webview_play_session() -> Option<String> {
	defaults_get::<String>(WEBVIEW_PLAY_SESSION_KEY).filter(|s| !s.is_empty())
}

pub fn clear_webview_play_session() {
	clear_string_default(WEBVIEW_PLAY_SESSION_KEY);
}

pub fn get_rejected_play_sessions() -> Vec<String> {
	defaults_get::<Vec<String>>(REJECTED_PLAY_SESSIONS_KEY)
		.unwrap_or_default()
		.into_iter()
		.filter(|s| !s.is_empty())
		.collect()
}

pub fn add_rejected_play_session(session: &str) {
	let trimmed = session.trim();
	if trimmed.is_empty() || trimmed.starts_with("eyJ") {
		return;
	}
	let fp = play_session_fingerprint(trimmed);
	let mut sessions = get_rejected_play_sessions();
	if sessions.iter().any(|s| s == &fp) {
		return;
	}
	sessions.push(fp);
	if sessions.len() > MAX_REJECTED_PLAY_SESSIONS {
		let excess = sessions.len() - MAX_REJECTED_PLAY_SESSIONS;
		sessions.drain(..excess);
	}
	defaults_set(
		REJECTED_PLAY_SESSIONS_KEY,
		DefaultValue::StringArray(sessions),
	);
}

pub fn is_rejected_play_session(session: &str) -> bool {
	let trimmed = session.trim();
	if trimmed.is_empty() {
		return true;
	}
	let fp = play_session_fingerprint(trimmed);
	get_rejected_play_sessions()
		.iter()
		.any(|s| s == &fp || s == trimmed)
}

pub fn clear_rejected_play_sessions() {
	clear_string_array_default(REJECTED_PLAY_SESSIONS_KEY);
}

/// Extract a raw cookie value by name from a `;`-delimited `Cookie` header.
pub fn cookie_value_from_header(cookie_header: &str, target_name: &str) -> Option<String> {
	for part in cookie_header.split(';') {
		let Some((name, value)) = part.trim().split_once('=') else {
			continue;
		};
		if name.trim().eq_ignore_ascii_case(target_name) {
			let v = value.trim();
			let v = v
				.strip_prefix('"')
				.and_then(|s| s.strip_suffix('"'))
				.unwrap_or(v)
				.trim();
			if !v.is_empty() {
				return Some(String::from(v));
			}
		}
	}
	None
}

/// Record fingerprints of any currently known `play_session` (both the
/// original `WKWebView` session and any rotated `Set-Cookie` session, plus any
/// legacy cookie snapshot) so reopening WebView login will not immediately
/// accept a stale cookie lingering in `WKWebsiteDataStore`. Always clears
/// legacy plaintext `web_cookies` once fingerprinted.
pub fn record_active_play_sessions_as_rejected() {
	if let Some(ps) = get_current_play_session() {
		add_rejected_play_session(&ps);
	}
	if let Some(ps) = get_webview_play_session() {
		add_rejected_play_session(&ps);
	}
	if let Some(cookies) = get_web_cookies() {
		if let Some(ps) = cookie_value_from_header(&cookies, "play_session") {
			add_rejected_play_session(&ps);
		}
		clear_web_cookies();
	}
}

/// When logged out (e.g., after upgrading from v4 while logged out, or if
/// Aidoku's debounced logout notification was missed), scrub any residual auth
/// or purchase cache state while preserving hashed `play_session` fingerprints.
pub fn scrub_legacy_state_if_logged_out() {
	if is_logged_in() {
		return;
	}
	let has_residual_state = defaults_get::<bool>("logged_in").unwrap_or(false)
		|| get_web_cookies().is_some()
		|| get_xsrf_token().is_some()
		|| get_current_play_session().is_some()
		|| get_webview_play_session().is_some()
		|| !get_cached_worknos().is_empty()
		|| get_last_viewed_workno().is_some();
	if has_residual_state {
		handle_logout();
	}
}

/// One-time migration for users upgrading from v4 (which stored raw plaintext
/// cookies in `web_cookies`): extract sanitized `XSRF-TOKEN` and SHA-256
/// `play_session` fingerprints if unset, then immediately scrub `web_cookies`.
pub fn migrate_legacy_web_cookies<F>(extract_xsrf: F)
where
	F: FnOnce(&str) -> Option<String>,
{
	let Some(raw) = get_web_cookies() else {
		return;
	};
	if get_xsrf_token().is_none()
		&& let Some(xsrf) = extract_xsrf(&raw)
	{
		set_xsrf_token(&xsrf);
	}
	if let Some(ps) = cookie_value_from_header(&raw, "play_session") {
		if get_current_play_session().is_none() {
			set_current_play_session(&ps);
		}
		if get_webview_play_session().is_none() {
			set_webview_play_session(&ps);
		}
	}
	clear_web_cookies();
}

/// Clear all authentication state, reading throttle state, and purchase caches.
pub fn clear_auth_state() {
	set_logged_in(false);
	clear_web_cookies();
	clear_xsrf_token();
	clear_current_play_session();
	clear_webview_play_session();
	clear_last_viewed_workno();
	clear_cached_worknos();
	clear_cached_page();
}

/// Handle logout or unrecoverable session expiry: remember a hashed fingerprint
/// of the stale `play_session` before wiping auth state and caches.
pub fn handle_logout() {
	record_active_play_sessions_as_rejected();
	clear_auth_state();
}

/// Store the full list of purchased work IDs for pagination.
pub fn set_cached_worknos(worknos: &[String]) {
	let joined: String = worknos.join(",");
	defaults_set(CACHED_WORKNOS_KEY, DefaultValue::String(joined));
}

/// Retrieve the cached list of purchased work IDs.
pub fn get_cached_worknos() -> Vec<String> {
	defaults_get::<String>(CACHED_WORKNOS_KEY)
		.filter(|s| !s.is_empty())
		.map(|s| s.split(',').map(|w| w.into()).collect())
		.unwrap_or_default()
}

pub fn clear_cached_worknos() {
	clear_string_default(CACHED_WORKNOS_KEY);
	clear_string_default(CACHED_SALES_DATES_KEY);
	clear_string_default(SALES_FETCHED_AT_KEY);
	clear_cached_series_maps();
}

const CACHED_SALES_DATES_KEY: &str = "cached_sales_dates";

/// Store sales dates as `"workno=date,workno=date,..."`.
pub fn set_cached_sales_dates(dates: &BTreeMap<String, String>) {
	let joined: String = dates
		.iter()
		.map(|(k, v)| format!("{}={}", k, v))
		.collect::<Vec<_>>()
		.join(",");
	defaults_set(CACHED_SALES_DATES_KEY, DefaultValue::String(joined));
}

/// Retrieve cached sales dates as workno → sales_date map.
pub fn get_cached_sales_dates() -> BTreeMap<String, String> {
	defaults_get::<String>(CACHED_SALES_DATES_KEY)
		.filter(|s| !s.is_empty())
		.map(|s| {
			s.split(',')
				.filter_map(|pair| {
					let (k, v) = pair.split_once('=')?;
					Some((String::from(k), String::from(v)))
				})
				.collect()
		})
		.unwrap_or_default()
}

/// Unix time when `/content/sales` last succeeded and populated [Self::get_cached_worknos].
pub fn get_sales_fetched_at() -> Option<i64> {
	defaults_get::<String>(SALES_FETCHED_AT_KEY).and_then(|s| s.parse().ok())
}

pub fn set_sales_fetched_at(ts: i64) {
	defaults_set(
		SALES_FETCHED_AT_KEY,
		DefaultValue::String(format!("{}", ts)),
	);
}

pub fn clear_cached_page() {
	clear_string_default("cached_page");
}

const CACHED_GENRES_KEY: &str = "cached_genres";
const CACHED_GENRES_LANG_KEY: &str = "cached_genres_lang";

/// Store resolved genre ID→name pairs as `"id:name\nid:name\n..."`.
pub fn set_cached_genres(value: &str) {
	defaults_set(CACHED_GENRES_KEY, DefaultValue::String(String::from(value)));
	defaults_set(
		CACHED_GENRES_LANG_KEY,
		DefaultValue::String(format!("{}", get_preferred_language() as i32)),
	);
}

/// Retrieve cached genre ID→name pairs.
/// Returns `None` if no cache exists or if the language setting has changed.
pub fn get_cached_genres() -> Option<String> {
	let cached_lang = defaults_get::<String>(CACHED_GENRES_LANG_KEY)
		.and_then(|s| s.parse::<i32>().ok())
		.unwrap_or(-1);
	if cached_lang != get_preferred_language() as i32 {
		return None;
	}
	defaults_get::<String>(CACHED_GENRES_KEY).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Series mapping cache: title_id → worknos
// ---------------------------------------------------------------------------

fn series_map_key(title_id: &str) -> String {
	format!("series_map_{}", title_id)
}

const SERIES_TITLE_IDS_KEY: &str = "series_title_ids";

/// Store the worknos belonging to a series.
pub fn set_cached_series_map(title_id: &str, worknos: &[String]) {
	let joined: String = worknos.join(",");
	defaults_set(&series_map_key(title_id), DefaultValue::String(joined));
}

/// Retrieve cached worknos for a series.
pub fn get_cached_series_map(title_id: &str) -> Vec<String> {
	defaults_get::<String>(&series_map_key(title_id))
		.filter(|s| !s.is_empty())
		.map(|s| s.split(',').map(|w| w.into()).collect())
		.unwrap_or_default()
}

/// Store the list of known series title_ids (for bulk clearing).
pub fn set_cached_series_title_ids(title_ids: &[String]) {
	let joined: String = title_ids.join(",");
	defaults_set(SERIES_TITLE_IDS_KEY, DefaultValue::String(joined));
}

/// Clear all cached series mappings.
pub fn clear_cached_series_maps() {
	let title_ids: Vec<String> = defaults_get::<String>(SERIES_TITLE_IDS_KEY)
		.filter(|s| !s.is_empty())
		.map(|s| s.split(',').map(|w| w.into()).collect())
		.unwrap_or_default();
	for tid in &title_ids {
		clear_string_default(&series_map_key(tid));
	}
	clear_string_default(SERIES_TITLE_IDS_KEY);
}

// ---------------------------------------------------------------------------
// Language cache
// ---------------------------------------------------------------------------

fn lang_cache_key(workno: &str) -> String {
	format!("lang_{}", workno)
}

pub fn get_cached_languages(workno: &str) -> Option<String> {
	defaults_get::<String>(&lang_cache_key(workno)).filter(|s| !s.is_empty())
}

pub fn set_cached_languages(workno: &str, value: &str) {
	defaults_set(
		&lang_cache_key(workno),
		DefaultValue::String(String::from(value)),
	);
}

// ---------------------------------------------------------------------------
// Language filter (Source Settings > Languages)
// ---------------------------------------------------------------------------

/// Read the user's selected languages from Aidoku's Source Settings and
/// return them as DLsite API code strings (e.g. `["JPN", "ENG"]`).
/// Returns an empty Vec when all languages are selected (no filtering).
pub fn get_selected_languages() -> Vec<String> {
	dlsite_common::settings::get_selected_languages()
		.iter()
		.map(|l| String::from(l.api_code()))
		.collect()
}

/// Check whether a work's cached language data matches any of the selected
/// DLsite language codes. Returns `true` if:
/// - `dlsite_codes` is empty (no filter active), OR
/// - the work has no cached language data (unknown = keep), OR
/// - at least one of the work's languages appears in `dlsite_codes`.
pub fn work_matches_languages(workno: &str, dlsite_codes: &[String]) -> bool {
	if dlsite_codes.is_empty() {
		return true;
	}
	let cached = match get_cached_languages(workno) {
		Some(c) => c,
		None => return true, // unknown language → don't filter out
	};
	// Cache format: "CODE:Label"
	match cached.split_once(':') {
		Some((code, _)) => dlsite_codes.iter().any(|c| c == code),
		None => true, // unparseable → don't filter out
	}
}

pub use dlsite_common::settings::get_work_type_setting;

// ---------------------------------------------------------------------------
// View history throttle cache
// ---------------------------------------------------------------------------

const LAST_VIEWED_KEY: &str = "last_viewed_workno";

pub fn get_last_viewed_workno() -> Option<String> {
	defaults_get::<String>(LAST_VIEWED_KEY).filter(|s| !s.is_empty())
}

pub fn set_last_viewed_workno(workno: &str) {
	defaults_set(LAST_VIEWED_KEY, DefaultValue::String(String::from(workno)));
}

pub fn clear_last_viewed_workno() {
	clear_string_default(LAST_VIEWED_KEY);
}

pub fn update_view_history_enabled() -> bool {
	defaults_get::<bool>("update_view_history").unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Sort settings
// ---------------------------------------------------------------------------

pub fn get_default_sort() -> SortOption {
	match defaults_get::<String>("default_sort").as_deref() {
		Some("Recently Opened") => SortOption::RecentlyOpened,
		Some("Release Date") => SortOption::ReleaseDate,
		Some("Writer/Circle Name") => SortOption::WriterCircle,
		Some("Title") => SortOption::Title,
		_ => SortOption::PurchaseDate,
	}
}

pub fn get_default_sort_ascending() -> bool {
	defaults_get::<String>("default_sort_ascending").as_deref() == Some("Ascending")
}

pub use dlsite_common::settings::get_default_content_ratings;
