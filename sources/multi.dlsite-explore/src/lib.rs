#![no_std]

use aidoku::{
	alloc::{String, Vec},
	prelude::*,
	register_source, FilterValue, HashMap, Home, HomeLayout, Listing, ListingProvider,
	Manga, MangaPageResult, NotificationHandler, Page, Result, Source, WebLoginHandler,
};

use dlsite_common::{explore, filters, home, settings};

const SITE_SLUGS: &[&str] = &["home", "soft"];
const IS_R18: bool = false;

struct DlsiteExplore;

impl Source for DlsiteExplore {
	fn new() -> Self {
		Self
	}

	fn get_search_manga_list(
		&self,
		query: Option<String>,
		page: i32,
		filter_list: Vec<FilterValue>,
	) -> Result<MangaPageResult> {
		let site_slug = filters::extract_site_filter(&filter_list, SITE_SLUGS);
		settings::sync_locale_cookie(site_slug);
		let sort = filters::extract_sort_filter(&filter_list);
		let language = filters::extract_language_filter(&filter_list);
		let work_types = filters::extract_work_type_filter(&filter_list);
		let content_rating_filter = filters::extract_content_rating_filter(&filter_list);
		let genre_filter = filters::extract_genre_filter(&filter_list);

		let result = explore::search_explore(&explore::ExploreSearchParams {
			site_slug,
			keyword: query.as_deref(),
			page,
			sort,
			languages: &language,
			work_types: &work_types,
			content_ratings: &content_rating_filter,
			genres: &genre_filter,
		})?;

		Ok(MangaPageResult {
			entries: result
				.works
				.into_iter()
				.map(|w| w.into_manga(site_slug))
				.collect(),
			has_next_page: result.has_next_page,
		})
	}

	fn get_manga_update(
		&self,
		mut manga: Manga,
		needs_details: bool,
		_needs_chapters: bool,
	) -> Result<Manga> {
		if settings::get_web_cookies().is_some() {
			settings::clear_web_cookies();
		}
		if needs_details {
			let (site_slug, product_id) = explore::split_key(&manga.key, SITE_SLUGS[0]);
			let locale = settings::get_preferred_language().locale_code();
			if let Ok(Some(public_work)) =
				dlsite_common::api::get_public_work_details(site_slug, product_id, Some(locale))
			{
				let updated = public_work.into_manga(site_slug);
				manga.copy_from(updated);
			}
		}
		// No chapters — works are not purchased.
		Ok(manga)
	}

	fn get_page_list(&self, _manga: Manga, _chapter: aidoku::Chapter) -> Result<Vec<Page>> {
		Ok(Vec::new())
	}
}

impl ListingProvider for DlsiteExplore {
	fn get_manga_list(&self, listing: Listing, page: i32) -> Result<MangaPageResult> {
		let site_slug = settings::get_site_slug(SITE_SLUGS[0]);
		settings::sync_locale_cookie(site_slug);
		let work_types = settings::get_work_type_setting();
		let languages = settings::get_selected_languages();

		let result = match listing.id.as_str() {
			"english_picks" => home::fetch_english_picks(site_slug, IS_R18, page),
			"translations" => home::fetch_translations(site_slug, page),
			"ranking" => home::fetch_ranking(site_slug, &work_types),
			"recommended" => home::fetch_recommended(site_slug, "top"),
			"recommended_en" => home::fetch_recommended(site_slug, "top_en"),
			"recommended_discount" => home::fetch_recommended(site_slug, "top_discount"),
			"new_works" => home::fetch_new_works(site_slug, IS_R18, &languages, page),
			"popular_works" => home::fetch_popular_works(site_slug, IS_R18, &languages, page),
			_ => {
				return Ok(MangaPageResult {
					entries: Vec::new(),
					has_next_page: false,
				})
			}
		}?;

		Ok(MangaPageResult {
			entries: result
				.works
				.into_iter()
				.map(|w| w.into_manga(site_slug))
				.collect(),
			has_next_page: result.has_next_page,
		})
	}
}

impl Home for DlsiteExplore {
	fn get_home(&self) -> Result<HomeLayout> {
		let site_slug = settings::get_site_slug(SITE_SLUGS[0]);
		settings::sync_locale_cookie(site_slug);
		let work_types = settings::get_work_type_setting();
		let languages = settings::get_selected_languages();
		home::build_explore_home(site_slug, IS_R18, &work_types, &languages)
	}
}

impl WebLoginHandler for DlsiteExplore {
	fn handle_web_login(&self, key: String, cookies: HashMap<String, String>) -> Result<bool> {
		if key != "login" {
			dlsite_common::debug_print!("[dlsite-explore] web login rejected invalid key `{key}`");
			bail!("Invalid login key: `{key}`");
		}

		let has_session = !cookies.is_empty();
		settings::set_logged_in(has_session);
		// Aidoku injects domain-scoped cookies from HTTPCookieStorage.shared;
		// never persist raw login.dlsite.com cookies in UserDefaults.
		settings::clear_web_cookies();

		Ok(has_session)
	}
}

impl NotificationHandler for DlsiteExplore {
	fn handle_notification(&self, notification: String) {
		if notification == "login" && !settings::is_logged_in() {
			settings::set_logged_in(false);
			settings::clear_web_cookies();
		}
	}
}

register_source!(
	DlsiteExplore,
	ListingProvider,
	Home,
	WebLoginHandler,
	NotificationHandler
);

#[cfg(test)]
mod tests {
	use aidoku::alloc::vec;
	use aidoku_test::aidoku_test;
	use dlsite_common::explore::*;
	use dlsite_common::settings::DlsiteLang;

	#[aidoku_test]
	fn cover_url_rj_product() {
		let url = cover_url_from_id("RJ01599911").unwrap();
		assert_eq!(
			url,
			"https://img.dlsite.jp/resize/images2/work/doujin/RJ01600000/RJ01599911_img_main_240x240.jpg"
		);
	}

	#[aidoku_test]
	fn cover_url_vj_product() {
		let url = cover_url_from_id("VJ01006082").unwrap();
		assert_eq!(
			url,
			"https://img.dlsite.jp/resize/images2/work/professional/VJ01007000/VJ01006082_img_main_240x240.jpg"
		);
	}

	#[aidoku_test]
	fn cover_url_bj_product() {
		let url = cover_url_from_id("BJ02452708").unwrap();
		assert_eq!(
			url,
			"https://img.dlsite.jp/resize/images2/work/books/BJ02453000/BJ02452708_img_main_240x240.jpg"
		);
	}

	#[aidoku_test]
	fn cover_url_exact_thousand() {
		let url = cover_url_from_id("RJ01000000").unwrap();
		assert_eq!(
			url,
			"https://img.dlsite.jp/resize/images2/work/doujin/RJ01000000/RJ01000000_img_main_240x240.jpg"
		);
	}

	#[aidoku_test]
	fn cover_url_rejects_overflow_negative_and_punctuation() {
		// u64::MAX overflows checked_add(999) and returns None cleanly.
		assert_eq!(cover_url_from_id("RJ18446744073709551615"), None);
		// i64::MAX succeeds without panicking or wrapping negative.
		assert_eq!(
			cover_url_from_id("RJ9223372036854775807").as_deref(),
			Some("https://img.dlsite.jp/resize/images2/work/doujin/RJ9223372036854776000/RJ9223372036854775807_img_main_240x240.jpg")
		);
		assert_eq!(cover_url_from_id("RJ-1000"), None);
		assert_eq!(cover_url_from_id("..1000"), None);
		assert_eq!(cover_url_from_id("/?1000"), None);
		assert_eq!(cover_url_from_id("RJ"), None);
	}

	#[aidoku_test]
	fn parse_age_adl() {
		assert_eq!(
			parse_age_from_attributes("RG45215,adl,male,ICG,JPN"),
			Some("adl".into())
		);
	}

	#[aidoku_test]
	fn parse_age_r15() {
		assert_eq!(
			parse_age_from_attributes("RG12345,r15,male,MNG,JPN"),
			Some("r15".into())
		);
	}

	#[aidoku_test]
	fn parse_age_general() {
		assert_eq!(
			parse_age_from_attributes("RG12345,general,male,SOU,JPN"),
			Some("general".into())
		);
	}

	#[aidoku_test]
	fn parse_age_empty() {
		assert_eq!(parse_age_from_attributes(""), None);
	}

	#[aidoku_test]
	fn build_search_url_basic() {
		let url = build_search_url(&ExploreSearchParams::new("maniax", 1, ExploreSort::Newest));
		assert_eq!(
			url,
			"https://www.dlsite.com/maniax/fsr/ajax/=/language/jp/order%5B0%5D/release_d/page/1"
		);
	}

	#[aidoku_test]
	fn build_search_url_different_site() {
		let url = build_search_url(&ExploreSearchParams::new("home", 1, ExploreSort::Trending));
		assert_eq!(
			url,
			"https://www.dlsite.com/home/fsr/ajax/=/language/jp/order%5B0%5D/trend/page/1"
		);
	}

	#[aidoku_test]
	fn build_search_url_with_single_language() {
		let langs = vec![DlsiteLang::ENG];
		let url = build_search_url(&ExploreSearchParams {
			languages: &langs,
			..ExploreSearchParams::new("maniax", 1, ExploreSort::Newest)
		});
		assert!(url.contains("/language/jp"));
		assert!(url.contains("/options_and_or/and"));
		assert!(url.contains("/options%5B0%5D/ENG"));
	}

	#[aidoku_test]
	fn build_search_url_with_multiple_languages() {
		let langs = vec![DlsiteLang::JPN, DlsiteLang::ENG];
		let url = build_search_url(&ExploreSearchParams {
			languages: &langs,
			..ExploreSearchParams::new("maniax", 1, ExploreSort::Newest)
		});
		assert!(url.contains("/language/jp"));
		assert!(url.contains("/options_and_or/and"));
		assert!(url.contains("/options%5B0%5D/JPN"));
		assert!(url.contains("/options%5B1%5D/ENG"));
	}

	#[aidoku_test]
	fn build_search_url_with_filters() {
		let types = vec!["MNG".into(), "WBT".into()];
		let ratings = vec!["r18".into()];
		let url = build_search_url(&ExploreSearchParams {
			keyword: Some("test"),
			page: 2,
			sort: ExploreSort::Trending,
			work_types: &types,
			content_ratings: &ratings,
			..ExploreSearchParams::new("maniax", 2, ExploreSort::Trending)
		});
		assert!(url.contains("/age_category%5B0%5D/adult"));
		assert!(url.contains("/work_type%5B0%5D/MNG"));
		assert!(url.contains("/work_type%5B1%5D/WBT"));
		assert!(url.contains("/keyword/test"));
		assert!(url.contains("/order%5B0%5D/trend"));
		assert!(url.contains("/page/2"));
	}

	#[aidoku_test]
	fn build_search_url_with_multiple_ratings() {
		let ratings = vec!["safe".into(), "r15".into()];
		let url = build_search_url(&ExploreSearchParams {
			content_ratings: &ratings,
			..ExploreSearchParams::new("maniax", 1, ExploreSort::Newest)
		});
		assert!(url.contains("/age_category%5B0%5D/general"));
		assert!(url.contains("/age_category%5B1%5D/r15"));
	}

	#[aidoku_test]
	fn build_search_url_with_genres() {
		let url = build_search_url(&ExploreSearchParams {
			genres: &[509, 66],
			..ExploreSearchParams::new("maniax", 1, ExploreSort::Newest)
		});
		assert!(url.contains("/genre%5B0%5D/509"));
		assert!(url.contains("/genre%5B1%5D/66"));
	}

	#[aidoku_test]
	fn build_search_url_encodes_keyword_and_rejects_bad_slug() {
		let url = build_search_url(&ExploreSearchParams {
			keyword: Some("foo/age_category[0]/adult?x=1#frag"),
			..ExploreSearchParams::new("../evil", 1, ExploreSort::Newest)
		});
		assert!(url.starts_with("https://www.dlsite.com/home/fsr/ajax/=/"));
		assert!(!url.contains("/age_category[0]/adult"));
		assert!(url.contains("/keyword/foo%2Fage_category%5B0%5D%2Fadult%3Fx%3D1%23frag/"));
	}

	#[aidoku_test]
	fn logout_notification_clears_explore_cookies() {
		use super::{DlsiteExplore, NotificationHandler, Source, WebLoginHandler};
		use aidoku::{
			HashMap,
			alloc::String,
			imports::defaults::{DefaultValue, defaults_set},
		};
		use dlsite_common::settings;

		let source = DlsiteExplore::new();
		let mut cookies = HashMap::new();
		cookies.insert("sid".into(), "secret123".into());
		assert!(source.handle_web_login("login".into(), cookies).unwrap());
		assert!(settings::is_logged_in());
		// Raw login cookies must never be persisted to UserDefaults.
		assert_eq!(settings::get_web_cookies(), None);

		// Simulate legacy cookies + Aidoku logout deleting `"login"` key.
		settings::set_web_cookies("sid=legacy");
		defaults_set("login", DefaultValue::String(String::new()));
		defaults_set("login", DefaultValue::Null);
		assert!(!settings::is_logged_in());

		source.handle_notification("login".into());
		assert!(!settings::is_logged_in());
		assert_eq!(settings::get_web_cookies(), None);
	}
}
