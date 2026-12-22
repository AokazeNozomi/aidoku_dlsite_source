use crate::debug_print;
use crate::models::PublicWork;
use aidoku::{
	alloc::{format, Vec},
	imports::net::Request,
	prelude::*,
	Result,
};

/// Validate a DLsite workno before interpolating into URLs or request payloads.
pub fn validate_workno(workno: &str) -> Result<()> {
	if workno.is_empty()
		|| workno.len() > 32
		|| !workno.bytes().all(|b| b.is_ascii_alphanumeric())
	{
		bail!("Invalid DLsite workno");
	}
	Ok(())
}

/// Validate that `site_slug` is an allowlisted DLsite sub-site slug.
pub fn validate_site_slug(site_slug: &str) -> Result<()> {
	match site_slug {
		"home" | "soft" | "maniax" | "pro" | "books" | "girls" | "bl" => Ok(()),
		_ => bail!("Invalid DLsite site slug"),
	}
}

/// Validate a locale query parameter (e.g. `en_US`, `ja_JP`).
pub fn validate_locale(locale: &str) -> Result<()> {
	if locale.is_empty()
		|| locale.len() > 16
		|| !locale
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
	{
		bail!("Invalid locale");
	}
	Ok(())
}

/// Fetch work details from the public DLsite product JSON API.
/// Used as a fallback when viewing a work that isn't purchased.
pub fn get_public_work_details(
	site_slug: &str,
	workno: &str,
	locale: Option<&str>,
) -> Result<Option<PublicWork>> {
	validate_site_slug(site_slug)?;
	validate_workno(workno)?;
	if let Some(loc) = locale {
		validate_locale(loc)?;
	}
	let base = format!("https://www.dlsite.com/{}", site_slug);
	let url = match locale {
		Some(loc) => format!(
			"{}/api/=/product.json?workno={}&locale={}",
			base, workno, loc
		),
		None => format!(
			"{}/api/=/product.json?workno={}",
			base, workno
		),
	};
	debug_print!("[dlsite] public detail → GET {}", url);

	let resp = Request::get(&url)?
		.header("Accept", "application/json")
		.send()?;

	let status = resp.status_code();
	let data = resp.get_data()?;
	if !(200..300).contains(&status) {
		debug_print!("[dlsite] public detail HTTP {} for {}", status, workno);
		return Ok(None);
	}

	let products: Vec<PublicWork> = serde_json::from_slice(&data).unwrap_or_default();
	Ok(products.into_iter().next())
}
