use aidoku::{
	Result,
	alloc::{String, Vec, collections::BTreeMap, format, vec},
	canvas::Rect,
	imports::canvas::{Canvas, ImageRef},
	prelude::*,
};

use dlsite_common::debug_print;

use super::models::{OptimizedInfo, PlayFile, PlayFileFiles, ZipTree};

// ---------------------------------------------------------------------------
// MT19937 PRNG (DLsite Play's init_genrand variant)
// ---------------------------------------------------------------------------

const MT_N: usize = 624;

struct Mt19937 {
	mt: [u32; MT_N],
	index: usize,
}

impl Mt19937 {
	fn new(seed: u32) -> Self {
		let mut mt = [seed; MT_N];
		for i in 1..MT_N {
			mt[i] = (1812433253u32)
				.wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30))
				.wrapping_add(i as u32);
			mt[i] &= 0xFFFF_FFFF;
		}
		Self { mt, index: MT_N }
	}

	fn generate_numbers(&mut self) {
		for i in 0..MT_N {
			let y = (self.mt[i] & 0x8000_0000) | (self.mt[(i + 1) % MT_N] & 0x7FFF_FFFF);
			self.mt[i] = self.mt[(i + 397) % MT_N] ^ (y >> 1);
			if y & 1 != 0 {
				self.mt[i] ^= 0x9908_B0DF;
			}
		}
	}

	fn next_u32(&mut self) -> u32 {
		if self.index >= MT_N {
			self.generate_numbers();
			self.index = 0;
		}
		let mut y = self.mt[self.index];
		y ^= y >> 11;
		y ^= (y << 7) & 0x9D2C_5680;
		y ^= (y << 15) & 0xEFC6_0000;
		y ^= y >> 18;
		self.index += 1;
		y
	}

	/// Random float in [0, 1) matching Python's random.random() behavior.
	fn random(&mut self) -> f64 {
		let a = (self.next_u32() >> 5) as f64;
		let b = (self.next_u32() >> 6) as f64;
		(a * 67108864.0 + b) / 9007199254740992.0
	}
}

/// Generate the tile permutation array used by DLsite Play's image scrambler.
///
/// Replicates the shuffle from dlsite-async's `_mt_tiles`:
/// iterates backwards, swapping each position with a random earlier one,
/// resetting the MT index counter after each step.
pub fn mt_tiles(seed: u32, length: usize) -> Vec<usize> {
	let mut rng = Mt19937::new(seed);
	let mut a: Vec<usize> = (0..length).collect();
	let mut pos = 0usize;

	for n in (0..length).rev() {
		let e = (rng.random() * (n + 1) as f64) as usize;
		a.swap(n, e);

		// DLsite's MT implementation resets the index counter after each step
		pos += 1;
		rng.index = pos;
	}

	a
}

// ---------------------------------------------------------------------------
// Image descrambling
// ---------------------------------------------------------------------------

const CRYPT_TILE_SIZE: i32 = 128;
const MAX_CRYPT_TILES: usize = 65_536;

/// Compute `(tiles_w, tiles_h, pad_w, pad_h, tile_count)` with checked integer
/// arithmetic so malicious `ziptree.json` dimensions cannot overflow or allocate
/// unbounded tile buffers.
fn checked_crypt_tile_dims(width: i32, height: i32) -> Result<(i32, i32, i32, i32, usize)> {
	if width <= 0 || height <= 0 {
		bail!("Invalid crypt image dimensions {}x{}", width, height);
	}
	let tiles_w = width
		.checked_add(CRYPT_TILE_SIZE - 1)
		.ok_or_else(|| error!("Crypt image width overflow: {}", width))?
		/ CRYPT_TILE_SIZE;
	let tiles_h = height
		.checked_add(CRYPT_TILE_SIZE - 1)
		.ok_or_else(|| error!("Crypt image height overflow: {}", height))?
		/ CRYPT_TILE_SIZE;
	let pad_w = tiles_w
		.checked_mul(CRYPT_TILE_SIZE)
		.ok_or_else(|| error!("Crypt image padded width overflow: {}", width))?;
	let pad_h = tiles_h
		.checked_mul(CRYPT_TILE_SIZE)
		.ok_or_else(|| error!("Crypt image padded height overflow: {}", height))?;
	let tile_count = (tiles_w as usize)
		.checked_mul(tiles_h as usize)
		.filter(|&n| n > 0 && n <= MAX_CRYPT_TILES)
		.ok_or_else(|| error!("Crypt image tile count out of bounds: {}x{}", tiles_w, tiles_h))?;
	Ok((tiles_w, tiles_h, pad_w, pad_h, tile_count))
}

/// Validate that a downloaded crypt image is complete before descrambling.
pub fn validate_crypt_image(
	response: &aidoku::ImageResponse,
	ctx: &aidoku::PageContext,
	width: i32,
	height: i32,
) -> Result<()> {
	let opt_name = ctx.get("optimized_name").map(|s| s.as_str()).unwrap_or("");

	if !(200..300).contains(&(response.code as i32)) {
		debug_print!(
			"[dlsite-play] crypt image HTTP {} for {} (expected {}x{})",
			response.code,
			opt_name,
			width,
			height
		);
		bail!(
			"Crypt image download failed with HTTP {} for {}",
			response.code,
			opt_name
		);
	}

	let img_w = response.image.width() as i32;
	let img_h = response.image.height() as i32;
	if img_w == 0 || img_h == 0 {
		debug_print!(
			"[dlsite-play] crypt image has zero dimensions for {} ({}x{})",
			opt_name,
			img_w,
			img_h
		);
		bail!("Crypt image has zero dimensions for {}", opt_name);
	}
	// Crypt images are split into 128px tiles, so the encoded image is padded
	// out to the next whole multiple of the tile size in each dimension.
	let (_, _, pad_w, pad_h, _) = checked_crypt_tile_dims(width, height)?;
	if img_w != pad_w || img_h != pad_h {
		debug_print!(
			"[dlsite-play] crypt image dimension mismatch for {}: got {}x{}, expected {}x{} (padded from {}x{})",
			opt_name,
			img_w,
			img_h,
			pad_w,
			pad_h,
			width,
			height
		);
		bail!(
			"Crypt image dimension mismatch for {}: got {}x{}, expected {}x{}",
			opt_name,
			img_w,
			img_h,
			pad_w,
			pad_h
		);
	}

	if let Some(expected_len) = ctx.get("length").and_then(|s| s.parse::<i64>().ok()) {
		let content_length = response
			.headers
			.iter()
			.find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
			.and_then(|(_, v)| v.parse::<i64>().ok());
		if let Some(actual_len) = content_length
			&& actual_len < expected_len
		{
			debug_print!(
				"[dlsite-play] crypt image Content-Length too small for {}: got {}, expected {}",
				opt_name,
				actual_len,
				expected_len
			);
			bail!(
				"Crypt image incomplete for {}: Content-Length {} < expected {}",
				opt_name,
				actual_len,
				expected_len
			);
		}
	}

	Ok(())
}

/// Returns true when the CDN token or session likely expired.
pub fn is_auth_failure(code: u16) -> bool {
	code == 401 || code == 403
}

/// Returns true if another fetch attempt is allowed.
pub fn should_retry(attempt: u32, max_attempts: u32) -> bool {
	attempt + 1 < max_attempts
}

/// Fetch a fresh optimized image URL after CDN token expiry.
pub fn refresh_optimized_url(ctx: &aidoku::PageContext) -> Result<String> {
	let workno = ctx
		.get("workno")
		.filter(|s| !s.is_empty())
		.ok_or_else(|| error!("Missing workno for crypt page URL refresh"))?;
	let opt_name = ctx
		.get("optimized_name")
		.filter(|s| !s.is_empty())
		.ok_or_else(|| error!("Missing optimized_name for crypt page URL refresh"))?;
	let token = super::api::download_token(workno)?;
	super::api::optimized_url(&token, opt_name)
}

/// Download a crypt page image and wrap it as an [ImageResponse] for validation.
pub fn fetch_crypt_image(url: &str) -> Result<aidoku::ImageResponse> {
	use aidoku::{HashMap, ImageRequest, ImageResponse};

	if !crate::settings::is_logged_in() {
		bail!("Not logged in. Log in from the source settings to access DLsite Play.");
	}
	let resp = super::http::play_image_get(url)?
		.send()
		.map_err(|_| error!("Crypt image fetch failed for {}", url))?;
	let status = resp.status_code();
	if status < 0 {
		bail!("Crypt image fetch failed for {}", url);
	}
	let image = resp
		.get_image()
		.map_err(|_| error!("Crypt image decode failed for {}", url))?;
	let mut headers = HashMap::new();
	if let Some(cl) = resp.get_header("Content-Length") {
		headers.insert("Content-Length".into(), cl);
	}
	Ok(ImageResponse {
		code: status as u16,
		headers,
		request: ImageRequest {
			url: Some(url.into()),
			headers: HashMap::new(),
		},
		image,
	})
}

fn try_process_crypt_response(
	response: &aidoku::ImageResponse,
	ctx: &aidoku::PageContext,
	width: i32,
	height: i32,
	opt_name: &str,
) -> Result<ImageRef> {
	validate_crypt_image(response, ctx, width, height)?;
	descramble_image(&response.image, opt_name, width, height)
}

/// Validate, descramble, and retry crypt page images for reliable offline downloads.
pub fn process_crypt_image(
	initial: aidoku::ImageResponse,
	ctx: &aidoku::PageContext,
	width: i32,
	height: i32,
) -> Result<ImageRef> {
	const MAX_ATTEMPTS: u32 = 3;

	if !crate::settings::is_logged_in() {
		bail!("Not logged in. Log in from the source settings to access DLsite Play.");
	}

	let opt_name = ctx.get("optimized_name").cloned().unwrap_or_default();
	let mut url = initial
		.request
		.url
		.clone()
		.ok_or_else(|| error!("Missing image URL for crypt page {}", opt_name))?;
	let mut response = initial;
	let mut last_err = error!("Crypt image processing failed for {}", opt_name);

	for attempt in 0..MAX_ATTEMPTS {
		match try_process_crypt_response(&response, ctx, width, height, &opt_name) {
			Ok(img) => return Ok(img),
			Err(e) => {
				debug_print!(
					"[dlsite-play] crypt image attempt {} failed for {} HTTP {}: {:?}",
					attempt + 1,
					opt_name,
					response.code,
					e
				);
				last_err = e;
				if !should_retry(attempt, MAX_ATTEMPTS) {
					break;
				}
				if is_auth_failure(response.code) {
					url = refresh_optimized_url(ctx)?;
				}
				response = match fetch_crypt_image(&url) {
					Ok(r) => r,
					Err(e) => {
						debug_print!(
							"[dlsite-play] crypt image refetch failed for {} attempt {}: {:?}",
							opt_name,
							attempt + 2,
							e
						);
						last_err = e;
						continue;
					}
				};
			}
		}
	}

	Err(last_err)
}

/// Descramble a DLsite Play encrypted image.
///
/// The image is split into 128x128px tiles and shuffled using MT19937.
/// We reverse the shuffle by computing the permutation and placing
/// tiles back in correct order via Canvas copy operations.
pub fn descramble_image(
	image: &ImageRef,
	optimized_name: &str,
	width: i32,
	height: i32,
) -> Result<ImageRef> {
	let (tiles_w, _, pad_w, pad_h, tile_count) = checked_crypt_tile_dims(width, height)?;

	let seed_str = optimized_name
		.get(5..12)
		.filter(|s| s.is_ascii())
		.ok_or_else(|| error!("optimized_name invalid or too short for seed extraction"))?;
	let seed = u32::from_str_radix(seed_str, 16)
		.map_err(|_| error!("Invalid hex seed in optimized_name: {}", seed_str))?;

	let tile_order = mt_tiles(seed, tile_count);

	// Build reverse mapping: shuffle[i] = source tile index for output position i
	let mut shuffle = vec![0usize; tile_count];
	for (v, &k) in tile_order.iter().enumerate() {
		if k < tile_count {
			shuffle[k] = v;
		}
	}

	// The scrambled image is padded out to whole 128px tiles, so its decoded
	// dimensions are the logical size rounded up to the next tile boundary.
	let img_w = image.width();
	let img_h = image.height();
	if img_w as i32 != pad_w || img_h as i32 != pad_h {
		bail!(
			"Image dimensions {}x{} do not match expected {}x{}",
			img_w as i32,
			img_h as i32,
			pad_w,
			pad_h
		);
	}

	let mut canvas = Canvas::new(img_w, img_h);

	for (i, &src_idx) in shuffle.iter().enumerate() {
		let src_x = (src_idx % tiles_w as usize) as f32 * CRYPT_TILE_SIZE as f32;
		let src_y = (src_idx / tiles_w as usize) as f32 * CRYPT_TILE_SIZE as f32;

		let dst_x = (i % tiles_w as usize) as f32 * CRYPT_TILE_SIZE as f32;
		let dst_y = (i / tiles_w as usize) as f32 * CRYPT_TILE_SIZE as f32;

		let src_rect = Rect::new(
			src_x,
			src_y,
			CRYPT_TILE_SIZE as f32,
			CRYPT_TILE_SIZE as f32,
		);
		let dst_rect = Rect::new(
			dst_x,
			dst_y,
			CRYPT_TILE_SIZE as f32,
			CRYPT_TILE_SIZE as f32,
		);

		canvas.copy_image(image, src_rect, dst_rect);
	}

	Ok(canvas.get_image())
}

// ---------------------------------------------------------------------------
// Page extraction from ziptree
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ChapterGroup {
	pub key: String,
	pub title: String,
	pub pages: Vec<(String, PlayFile)>,
}

/// Extract ordered chapter groups from a ziptree.
///
/// - Images are grouped by their full parent folder path (any depth).
/// - PDF files are expanded and each PDF file path becomes its own chapter.
pub fn extract_chapter_groups(tree: &ZipTree) -> Vec<ChapterGroup> {
	let entries = tree.walk();

	let mut image_groups: BTreeMap<String, Vec<(String, PlayFile)>> = BTreeMap::new();
	let mut pdf_groups: BTreeMap<String, Vec<(String, PlayFile)>> = BTreeMap::new();

	for (path, pf) in entries {
		match pf.file_type.as_str() {
			"image" => {
				if pf.optimized_name().is_some() {
					let folder = parent_folder_path(&path);
					image_groups.entry(folder).or_default().push((path, pf));
				}
			}
			"pdf" => {
				let pages = expand_pdf_pages(&path, &pf);
				if !pages.is_empty() {
					pdf_groups.entry(path).or_default().extend(pages);
				}
			}
			_ => {}
		}
	}

	let mut chapters: Vec<ChapterGroup> = Vec::new();

	for (folder, mut pages) in image_groups {
		pages.sort_by(|a, b| natural_cmp(&a.0, &b.0));
		let title = if folder == "root" {
			"root".into()
		} else {
			folder.clone()
		};
		chapters.push(ChapterGroup {
			key: format!("img:{}", folder),
			title,
			pages,
		});
	}

	for (pdf_path, mut pages) in pdf_groups {
		pages.sort_by(|a, b| natural_cmp(&a.0, &b.0));
		chapters.push(ChapterGroup {
			key: format!("pdf:{}", pdf_path),
			title: pdf_path,
			pages,
		});
	}

	chapters.sort_by(|a, b| natural_cmp(&a.title, &b.title));
	chapters
}

/// Expand a PDF PlayFile into individual page PlayFiles.
fn expand_pdf_pages(path: &str, playfile: &PlayFile) -> Vec<(String, PlayFile)> {
	let pages = match &playfile.files.page {
		Some(pages) => pages,
		None => return Vec::new(),
	};

	let mut result = Vec::new();
	for (idx, page) in pages.iter().enumerate() {
		let opt = match &page.optimized {
			Some(o) if o.name.is_some() => o,
			_ => continue,
		};

		let synthetic = PlayFile {
			length: opt.length.unwrap_or(0),
			file_type: "image".into(),
			files: PlayFileFiles {
				optimized: Some(OptimizedInfo {
					name: opt.name.clone(),
					length: opt.length,
					width: opt.width,
					height: opt.height,
					crypt: opt.crypt,
				}),
				page: None,
			},
			hashname: opt.name.clone().unwrap_or_default(),
		};

		let page_path = format!("{}#{:04}", path, idx);
		result.push((page_path, synthetic));
	}

	result
}

pub(crate) fn parent_folder_path(path: &str) -> String {
	match path.rsplit_once('/') {
		Some((parent, _)) if !parent.is_empty() => parent.into(),
		_ => "root".into(),
	}
}

// ---------------------------------------------------------------------------
// Natural sort comparison
// ---------------------------------------------------------------------------

enum NatChunk<'a> {
	Text(&'a str),
	Num(u64),
}

fn natural_chunks(s: &str) -> Vec<NatChunk<'_>> {
	let mut chunks = Vec::new();
	let mut i = 0;
	let bytes = s.as_bytes();
	while i < bytes.len() {
		if bytes[i].is_ascii_digit() {
			let start = i;
			while i < bytes.len() && bytes[i].is_ascii_digit() {
				i += 1;
			}
			let num_str = &s[start..i];
			let num = num_str.parse::<u64>().unwrap_or(0);
			chunks.push(NatChunk::Num(num));
		} else {
			let start = i;
			while i < bytes.len() && !bytes[i].is_ascii_digit() {
				i += 1;
			}
			chunks.push(NatChunk::Text(&s[start..i]));
		}
	}
	chunks
}

pub(crate) fn natural_cmp(a: &str, b: &str) -> core::cmp::Ordering {
	let ca = natural_chunks(a);
	let cb = natural_chunks(b);

	for (ac, bc) in ca.iter().zip(cb.iter()) {
		let ord = match (ac, bc) {
			(NatChunk::Num(na), NatChunk::Num(nb)) => na.cmp(nb),
			(NatChunk::Text(ta), NatChunk::Text(tb)) => ta.to_lowercase().cmp(&tb.to_lowercase()),
			(NatChunk::Num(_), NatChunk::Text(_)) => core::cmp::Ordering::Less,
			(NatChunk::Text(_), NatChunk::Num(_)) => core::cmp::Ordering::Greater,
		};
		if ord != core::cmp::Ordering::Equal {
			return ord;
		}
	}

	ca.len().cmp(&cb.len())
}

#[cfg(test)]
mod tests {
	use super::super::models::RawTreeEntry;
	use super::*;
	use aidoku::alloc::string::ToString;
	use aidoku_test::aidoku_test;
	use core::cmp::Ordering;

	// -- mt_tiles tests --

	#[aidoku_test]
	fn mt_tiles_deterministic() {
		let a = mt_tiles(12345, 8);
		let b = mt_tiles(12345, 8);
		assert_eq!(a, b);
	}

	#[aidoku_test]
	fn mt_tiles_is_permutation() {
		let tiles = mt_tiles(42, 16);
		assert_eq!(tiles.len(), 16);
		let mut sorted = tiles.clone();
		sorted.sort();
		let expected: Vec<usize> = (0..16).collect();
		assert_eq!(sorted, expected);
	}

	#[aidoku_test]
	fn mt_tiles_length_one() {
		let tiles = mt_tiles(999, 1);
		assert_eq!(tiles, vec![0]);
	}

	#[aidoku_test]
	fn mt_tiles_different_seeds_differ() {
		let a = mt_tiles(1, 10);
		let b = mt_tiles(2, 10);
		assert_ne!(a, b);
	}

	// -- crypt image validation tests --

	const PNG_1X1: &[u8] = &[
		0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
		0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
		0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
		0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
		0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
	];

	fn test_crypt_context() -> aidoku::PageContext {
		let mut ctx = aidoku::PageContext::new();
		ctx.insert("optimized_name".into(), "abcde1234567.webp".into());
		ctx.insert("length".into(), "5000".into());
		ctx
	}

	fn test_image_response(
		code: u16,
		image: ImageRef,
		headers: &[(&str, &str)],
	) -> aidoku::ImageResponse {
		let mut hdrs = aidoku::HashMap::new();
		for (k, v) in headers {
			hdrs.insert((*k).into(), (*v).into());
		}
		aidoku::ImageResponse {
			code,
			headers: hdrs,
			request: aidoku::ImageRequest {
				url: None,
				headers: aidoku::HashMap::new(),
			},
			image,
		}
	}

	#[aidoku_test]
	fn validate_crypt_image_rejects_http_error() {
		let image = ImageRef::new(PNG_1X1);
		let response = test_image_response(403, image, &[]);
		let ctx = test_crypt_context();
		assert!(validate_crypt_image(&response, &ctx, 1, 1).is_err());
	}

	#[aidoku_test]
	fn validate_crypt_image_rejects_dimension_mismatch() {
		let image = ImageRef::new(PNG_1X1);
		let response = test_image_response(200, image, &[]);
		let ctx = test_crypt_context();
		assert!(validate_crypt_image(&response, &ctx, 800, 600).is_err());
	}

	#[aidoku_test]
	fn validate_crypt_image_rejects_short_content_length() {
		let image = ImageRef::new(PNG_1X1);
		let response = test_image_response(200, image, &[("Content-Length", "100")]);
		let ctx = test_crypt_context();
		assert!(validate_crypt_image(&response, &ctx, 1, 1).is_err());
	}

	#[aidoku_test]
	fn descramble_image_rejects_dimension_mismatch() {
		let image = ImageRef::new(PNG_1X1);
		assert!(descramble_image(&image, "abcde1234567.webp", 128, 128).is_err());
	}

	#[aidoku_test]
	fn descramble_and_validate_handle_multibyte_utf8_and_overflow_dims() {
		let image = ImageRef::new(PNG_1X1);
		// Multi-byte UTF-8 where byte offsets 5..12 land inside characters must return Err, not panic.
		assert!(descramble_image(&image, "日本語テスト画像.webp", 128, 128).is_err());
		// Overflowing dimensions must return Err, not panic or wrap.
		assert!(descramble_image(&image, "abcde1234567.webp", i32::MAX, 128).is_err());
		assert!(checked_crypt_tile_dims(0, 128).is_err());
		assert!(checked_crypt_tile_dims(-1, 128).is_err());
		assert!(checked_crypt_tile_dims(i32::MAX, 128).is_err());
	}

	#[aidoku_test]
	fn fetch_crypt_image_fails_closed_when_logged_out() {
		crate::settings::clear_auth_state();
		assert!(fetch_crypt_image("https://play.dl.dlsite.com/dl/optimized/a.webp").is_err());
	}

	#[aidoku_test]
	fn is_auth_failure_detects_401_and_403() {
		assert!(is_auth_failure(401));
		assert!(is_auth_failure(403));
		assert!(!is_auth_failure(200));
		assert!(!is_auth_failure(500));
	}

	#[aidoku_test]
	fn should_retry_respects_max_attempts() {
		assert!(should_retry(0, 3));
		assert!(should_retry(1, 3));
		assert!(!should_retry(2, 3));
		assert!(!should_retry(0, 1));
	}

	#[aidoku_test]
	fn refresh_optimized_url_requires_workno() {
		let mut ctx = aidoku::PageContext::new();
		ctx.insert("optimized_name".into(), "abcde1234567.webp".into());
		assert!(refresh_optimized_url(&ctx).is_err());
	}

	#[aidoku_test]
	fn refresh_optimized_url_requires_optimized_name() {
		let mut ctx = aidoku::PageContext::new();
		ctx.insert("workno".into(), "RJ123456".into());
		assert!(refresh_optimized_url(&ctx).is_err());
	}

	// -- natural_cmp tests --

	#[aidoku_test]
	fn natural_cmp_numeric_order() {
		assert_eq!(natural_cmp("file1.txt", "file2.txt"), Ordering::Less);
		assert_eq!(natural_cmp("file2.txt", "file10.txt"), Ordering::Less);
		assert_eq!(natural_cmp("file10.txt", "file1.txt"), Ordering::Greater);
	}

	#[aidoku_test]
	fn natural_cmp_equal() {
		assert_eq!(natural_cmp("abc", "abc"), Ordering::Equal);
		assert_eq!(natural_cmp("page001", "page001"), Ordering::Equal);
	}

	#[aidoku_test]
	fn natural_cmp_case_insensitive() {
		assert_eq!(natural_cmp("Chapter", "chapter"), Ordering::Equal);
		assert_eq!(natural_cmp("ABC", "abc"), Ordering::Equal);
	}

	#[aidoku_test]
	fn natural_cmp_pure_numbers() {
		assert_eq!(natural_cmp("1", "2"), Ordering::Less);
		assert_eq!(natural_cmp("10", "2"), Ordering::Greater);
		assert_eq!(natural_cmp("100", "100"), Ordering::Equal);
	}

	#[aidoku_test]
	fn natural_cmp_mixed_prefix() {
		assert_eq!(natural_cmp("img001", "img002"), Ordering::Less);
		assert_eq!(natural_cmp("img010", "img2"), Ordering::Greater);
	}

	#[aidoku_test]
	fn natural_cmp_different_lengths() {
		assert_eq!(natural_cmp("a", "a1"), Ordering::Less);
		assert_eq!(natural_cmp("a1", "a"), Ordering::Greater);
	}

	// -- parent_folder_path tests --

	#[aidoku_test]
	fn parent_folder_of_nested_path() {
		assert_eq!(
			parent_folder_path("folder/sub/file.jpg"),
			"folder/sub".to_string()
		);
	}

	#[aidoku_test]
	fn parent_folder_of_single_level() {
		assert_eq!(parent_folder_path("folder/file.jpg"), "folder".to_string());
	}

	#[aidoku_test]
	fn parent_folder_of_root_file() {
		assert_eq!(parent_folder_path("file.jpg"), "root".to_string());
	}

	#[aidoku_test]
	fn parent_folder_no_slash() {
		assert_eq!(parent_folder_path("filename"), "root".to_string());
	}

	// -- extract_chapter_groups tests --

	#[aidoku_test]
	fn extract_chapter_groups_images_grouped_by_folder() {
		use aidoku::alloc::collections::BTreeMap;

		let mut playfiles = BTreeMap::new();
		playfiles.insert(
			"hash1".into(),
			PlayFile {
				length: 100,
				file_type: "image".into(),
				files: PlayFileFiles {
					optimized: Some(OptimizedInfo {
						name: Some("opt1.webp".into()),
						length: Some(50),
						width: Some(800),
						height: Some(600),
						crypt: None,
					}),
					page: None,
				},
				hashname: "hash1".into(),
			},
		);
		playfiles.insert(
			"hash2".into(),
			PlayFile {
				length: 200,
				file_type: "image".into(),
				files: PlayFileFiles {
					optimized: Some(OptimizedInfo {
						name: Some("opt2.webp".into()),
						length: Some(60),
						width: Some(800),
						height: Some(600),
						crypt: None,
					}),
					page: None,
				},
				hashname: "hash2".into(),
			},
		);

		let tree = ZipTree {
			hash: "abc".into(),
			playfiles,
			tree: vec![RawTreeEntry {
				entry_type: "folder".into(),
				name: Some("chapter1".into()),
				path: Some("chapter1".into()),
				hashname: None,
				children: Some(vec![
					RawTreeEntry {
						entry_type: "file".into(),
						name: Some("page1.jpg".into()),
						path: None,
						hashname: Some("hash1".into()),
						children: None,
					},
					RawTreeEntry {
						entry_type: "file".into(),
						name: Some("page2.jpg".into()),
						path: None,
						hashname: Some("hash2".into()),
						children: None,
					},
				]),
			}],
		};

		let groups = extract_chapter_groups(&tree);
		assert_eq!(groups.len(), 1);
		assert_eq!(groups[0].key, "img:chapter1");
		assert_eq!(groups[0].pages.len(), 2);
	}

	#[aidoku_test]
	fn extract_chapter_groups_root_level_images() {
		use aidoku::alloc::collections::BTreeMap;

		let mut playfiles = BTreeMap::new();
		playfiles.insert(
			"h1".into(),
			PlayFile {
				length: 100,
				file_type: "image".into(),
				files: PlayFileFiles {
					optimized: Some(OptimizedInfo {
						name: Some("o1.webp".into()),
						length: None,
						width: None,
						height: None,
						crypt: None,
					}),
					page: None,
				},
				hashname: "h1".into(),
			},
		);

		let tree = ZipTree {
			hash: "def".into(),
			playfiles,
			tree: vec![RawTreeEntry {
				entry_type: "file".into(),
				name: Some("cover.jpg".into()),
				path: None,
				hashname: Some("h1".into()),
				children: None,
			}],
		};

		let groups = extract_chapter_groups(&tree);
		assert_eq!(groups.len(), 1);
		assert_eq!(groups[0].key, "img:root");
		assert_eq!(groups[0].title, "root");
	}
}
