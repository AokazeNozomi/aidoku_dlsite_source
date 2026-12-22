#![no_std]

use aidoku::{
	Chapter, FilterValue, HashMap, Home, HomeComponent, HomeComponentValue, HomeLayout,
	HomePartialResult, ImageRequestProvider, ImageResponse, Link, Listing, ListingKind,
	ListingProvider, Manga, MangaPageResult, NotificationHandler, Page, PageContent,
	PageContext, PageImageProcessor, Result, Source, WebLoginHandler,
	alloc::{
		String, Vec,
		collections::{BTreeMap, BTreeSet},
		format,
		string::ToString,
	},
	imports::{
		canvas::ImageRef,
		net::{Request, TimeUnit, set_rate_limit},
		std::{current_date, send_partial_result},
	},
	prelude::*,
	register_source,
};

mod models;
mod play;
mod public;
mod settings;

use dlsite_common::debug_print;

/// DLsite sub-site slug used for public API calls.
const DLSITE_SITE_SLUG: &str = "maniax";

const PAGE_SIZE: usize = 20;
/// Skip duplicate `/content/sales` calls when Aidoku requests page 1 several times in a row.
const SALES_CACHE_MAX_AGE_SEC: i64 = 120;

use settings::SortOption;

struct SortKey {
	/// `sales_date` from `/content/sales` (ISO-8601 purchase timestamp).
	purchase_date: String,
	/// `accessed_at` from view_histories (empty if not in history).
	recently_opened: String,
	/// `regist_date` from the work.
	release_date: String,
	/// Maker/circle name (lowercased for case-insensitive sort).
	writer_name: String,
	/// Title (lowercased for case-insensitive sort).
	title: String,
}

struct WorkFilterParams<'a> {
	q_lower: Option<&'a str>,
	q_raw: Option<&'a str>,
	work_types: &'a [String],
	work_type_exclude: &'a [String],
	translation_filter: Option<&'a str>,
	genre_filter: &'a [u32],
	genre_exclude: &'a [u32],
	content_rating_filter: &'a [String],
	language_filter: &'a [String],
	series_name: Option<&'a str>,
}

struct ListFilterParams {
	work_types: Vec<String>,
	work_type_exclude: Vec<String>,
	translation_filter: Option<String>,
	genre_filter: Vec<u32>,
	genre_exclude: Vec<u32>,
	content_rating_filter: Vec<String>,
	language_filter: Vec<String>,
}

struct SortParams {
	option: SortOption,
	ascending: bool,
}

struct DlsitePlay;

impl Source for DlsitePlay {
	fn new() -> Self {
		Self
	}

	fn get_search_manga_list(
		&self,
		query: Option<String>,
		page: i32,
		filters: Vec<FilterValue>,
	) -> Result<MangaPageResult> {
		let (work_types, work_type_exclude) = extract_work_type_filter(&filters);
		let translation_filter = extract_translation_filter(&filters);
		let (genre_filter, genre_exclude) = extract_genre_filter(&filters);
		let content_rating_filter = extract_content_rating_filter(&filters);
		let (sort_option, sort_ascending) = extract_sort_filter(&filters);
		let language_filter = extract_language_filter(&filters);
		let language_filter = if language_filter.is_empty() {
			settings::get_selected_languages()
		} else {
			language_filter
		};
		get_manga_list_inner(
			query,
			page,
			ListFilterParams {
				work_types,
				work_type_exclude,
				translation_filter,
				genre_filter,
				genre_exclude,
				content_rating_filter,
				language_filter,
			},
			SortParams {
				option: sort_option,
				ascending: sort_ascending,
			},
		)
	}

	fn get_manga_update(
		&self,
		mut manga: Manga,
		needs_details: bool,
		needs_chapters: bool,
	) -> Result<Manga> {
		if !settings::is_logged_in() {
			settings::scrub_legacy_state_if_logged_out();
		}
		let is_series = manga.key.starts_with("series:");

		if is_series {
			self.update_series_manga(&mut manga, needs_details, needs_chapters)?;
		} else {
			self.update_single_manga(&mut manga, needs_details, needs_chapters)?;
		}

		Ok(manga)
	}

	fn get_page_list(&self, manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
		if !settings::is_logged_in() {
			settings::scrub_legacy_state_if_logged_out();
			bail!("Not logged in. Log in from the source settings to read purchased works.");
		}
		// For series chapters, the key is "{workno}:{internal_key}".
		// For non-series chapters, the key is just the internal key and
		// the workno comes from manga.key.
		let (workno, chapter_key) = if manga.key.starts_with("series:") {
			split_series_chapter_key(&chapter.key)
		} else {
			(manga.key.as_str(), chapter.key.as_str())
		};

		let token = play::download_token(workno)?;
		let ziptree = play::fetch_ziptree(&token)?;
		let chapter_groups = play::extract_chapter_groups(&ziptree);
		let pages = chapter_groups
			.into_iter()
			.find(|group| group.key == chapter_key)
			.map(|group| group.pages)
			.ok_or_else(|| error!("Unable to find chapter pages for key '{}'", chapter.key))?;

		let mut result: Vec<Page> = Vec::new();

		// Prepend the work's cover image as the first page of the first
		// chapter (chapter_number == 1). For series entries each volume's
		// first chapter gets its own cover.
		let is_first_chapter = chapter
			.chapter_number
			.map(|n| (n - 1.0).abs() < 0.01)
			.unwrap_or(false);
		if is_first_chapter
			&& let Some(cover_url) = work_cover_url(workno) {
				result.push(Page {
					content: PageContent::url(cover_url),
					..Default::default()
				});
			}

		for (_path, pf) in pages {
			let opt_name = pf.optimized_name().unwrap_or_default().to_string();
			let url = play::optimized_url(&token, &opt_name)?;

			let mut context = PageContext::new();
			context.insert("optimized_name".into(), opt_name);

			if pf.is_crypt() {
				context.insert("crypt".into(), "true".into());
				context.insert("workno".into(), workno.to_string());
				if let Some((w, h)) = pf.crypt_dimensions() {
					context.insert("width".into(), w.to_string());
					context.insert("height".into(), h.to_string());
				}
				if let Some(len) = pf.optimized_length() {
					context.insert("length".into(), len.to_string());
				}
			}

			result.push(Page {
				content: PageContent::url_context(url, context),
				..Default::default()
			});
		}

		// Update "recently opened" on DLsite (fire-and-forget).
		// Throttle: skip if we already touched this workno recently
		// (avoids spamming during bulk downloads).
		touch_view_history(workno);

		Ok(result)
	}
}

impl DlsitePlay {
	/// Update a single (non-series) manga entry.
	fn update_single_manga(
		&self,
		manga: &mut Manga,
		needs_details: bool,
		needs_chapters: bool,
	) -> Result<()> {
		let mut release_date: Option<i64> = None;
		let mut is_purchased = false;

		if needs_details || needs_chapters {
			// Try the authenticated Play API first when logged in.
			let resp = if settings::is_logged_in() {
				play::get_works(core::slice::from_ref(&manga.key)).ok()
			} else {
				None
			};
			let play_work = resp.and_then(|mut r| {
				let series = core::mem::take(&mut r.series);
				r.works.into_iter().next().map(|w| (w, series))
			});

			if let Some((work, series)) = play_work {
				// get_works returns metadata for any work when logged in,
				// so check the sales cache to confirm actual purchase status.
				let cached_worknos = settings::get_cached_worknos();
				is_purchased = cached_worknos.iter().any(|w| w == &work.workno);
				release_date = work.release_date_timestamp();
				if needs_details {
					let genre_names = resolve_genre_names(&[&work]);
					let series_names = build_series_lookup(&series);
					let cached_dates = settings::get_cached_sales_dates();
					let pd = cached_dates.get(&work.workno).map(|s| s.as_str());
					let updated = work.into_manga_with_date(&genre_names, &series_names, pd);
					manga.copy_from(updated);

					if let Some(label) = get_work_language(&manga.key) {
						let mut tags = manga.tags.take().unwrap_or_default();
						let tag = format!("Lang: {}", label);
						if !tags.contains(&tag) {
							tags.push(tag);
						}
						manga.tags = Some(tags);

						let mut desc = manga.description.take().unwrap_or_default();
						desc.push('\n');
						desc.push_str(&format!("Language: {}", label));
						manga.description = Some(desc);
					}
				}
			} else if needs_details {
				// Fallback to public product API for non-purchased works.
				let locale = settings::get_preferred_language().locale_code();
				if let Ok(Some(public_work)) =
					public::get_public_work_details(DLSITE_SITE_SLUG, &manga.key, Some(locale))
				{
					let updated = public_work.into_manga(DLSITE_SITE_SLUG);
					manga.copy_from(updated);
				}
			}
		}

		// Chapters are only available for purchased works.
		if needs_chapters && is_purchased {
			let token = play::download_token(&manga.key)?;
			let ziptree = play::fetch_ziptree(&token)?;
			let chapter_groups = play::extract_chapter_groups(&ziptree);

			let chapters: Vec<Chapter> = chapter_groups
				.into_iter()
				.enumerate()
				.map(|(idx, group)| {
					let url = group
						.pages
						.first()
						.map(|(path, _)| play_viewer_url(&manga.key, path));
					Chapter {
						key: group.key,
						title: Some(format!("{} ({} pages)", group.title, group.pages.len())),
						chapter_number: Some((idx + 1) as f32),
						date_uploaded: release_date,
						url,
						..Default::default()
					}
				})
				.collect();

			manga.chapters = Some(chapters);
		}

		Ok(())
	}

	/// Update a series manga entry: fetch all member works, build chapters.
	fn update_series_manga(
		&self,
		manga: &mut Manga,
		needs_details: bool,
		needs_chapters: bool,
	) -> Result<()> {
		if !settings::is_logged_in() {
			return Ok(());
		}
		let title_id = manga
			.key
			.strip_prefix("series:")
			.unwrap_or(&manga.key)
			.to_string();

		let member_worknos = settings::get_cached_series_map(&title_id);
		if member_worknos.is_empty() {
			debug_print!("[dlsite-play] series {} has no cached members", title_id);
			return Ok(());
		}

		let resp = play::get_works(&member_worknos)?;
		let mut works = resp.works;
		sort_works_by_volume(&mut works);

		if needs_details {
			let work_refs: Vec<&models::PurchaseWork> = works.iter().collect();
			let genre_names = resolve_genre_names(&work_refs);
			let series_names = build_series_lookup(&resp.series);
			let sname = series_names
				.get(&title_id)
				.cloned()
				.or_else(|| models::derive_series_name(&works))
				.unwrap_or_else(|| title_id.clone());
			let cached_dates = settings::get_cached_sales_dates();
			let earliest_purchase: Option<String> = works
				.iter()
				.filter_map(|w| cached_dates.get(&w.workno))
				.min()
				.cloned();
			let updated = models::series_manga(
				&title_id,
				&sname,
				&works,
				&genre_names,
				earliest_purchase.as_deref(),
			);
			manga.copy_from(updated);

			// Collect languages from all member works (purchased editions only).
			let mut seen = BTreeSet::new();
			let mut tags = manga.tags.take().unwrap_or_default();
			let mut lang_labels: Vec<String> = Vec::new();
			for w in &works {
				if let Some(label) = get_work_language(&w.workno)
					&& seen.insert(label.clone()) {
						let tag = format!("Lang: {}", label);
						if !tags.contains(&tag) {
							tags.push(tag);
						}
						lang_labels.push(label);
					}
			}
			manga.tags = Some(tags);
			if !lang_labels.is_empty() {
				let mut desc = manga.description.take().unwrap_or_default();
				desc.push('\n');
				desc.push_str(&format!("Languages: {}", lang_labels.join(", ")));
				manga.description = Some(desc);
			}
		}

		if needs_chapters {
			let mut chapters: Vec<Chapter> = Vec::new();

			for (vol_idx, work) in works.iter().enumerate() {
				let vol_num = work
					.series
					.as_ref()
					.and_then(|s| s.volume_number)
					.map(|v| v as f32)
					.unwrap_or((vol_idx + 1) as f32);
				let release_date = work.release_date_timestamp();
				let work_title = work
					.name
					.as_ref()
					.map(|n| n.best())
					.unwrap_or_else(|| work.workno.clone());

				let language = get_work_language(&work.workno);

				let token = play::download_token(&work.workno)?;
				let ziptree = play::fetch_ziptree(&token)?;
				let chapter_groups = play::extract_chapter_groups(&ziptree);
				let num_groups = chapter_groups.len();

				for (ch_idx, group) in chapter_groups.into_iter().enumerate() {
					let title = if num_groups == 1 {
						// For works with a single chapter group, just use the
						// work title as the chapter title — the `volume_number`
						// already carries the volume information.
						format!("{} ({} pages)", work_title, group.pages.len())
					} else {
						format!(
							"{} — {} ({} pages)",
							work_title,
							group.title,
							group.pages.len()
						)
					};

					let url = group
						.pages
						.first()
						.map(|(path, _)| play_viewer_url(&work.workno, path));

					chapters.push(Chapter {
						key: format!("{}:{}", work.workno, group.key),
						title: Some(title),
						volume_number: Some(vol_num),
						chapter_number: Some((ch_idx + 1) as f32),
						date_uploaded: release_date,
						url,
						language: language.clone(),
						..Default::default()
					});
				}
			}

			manga.chapters = Some(chapters);
		}

		Ok(())
	}
}

impl ListingProvider for DlsitePlay {
	fn get_manga_list(&self, listing: Listing, page: i32) -> Result<MangaPageResult> {
		match listing.id.as_str() {
			"library" => {
				if !settings::is_logged_in() {
					settings::scrub_legacy_state_if_logged_out();
					bail!("Not logged in. Log in from the source settings to view your library.");
				}
				let work_types = settings::get_work_type_setting();
				let content_rating_filter = settings_content_rating_to_filter();
				let sort_option = settings::get_default_sort();
				let sort_ascending = settings::get_default_sort_ascending();
				let language_filter = settings::get_selected_languages();
				get_manga_list_inner(
					None,
					page,
					ListFilterParams {
						work_types,
						work_type_exclude: Vec::new(),
						translation_filter: None,
						genre_filter: Vec::new(),
						genre_exclude: Vec::new(),
						content_rating_filter,
						language_filter,
					},
					SortParams {
						option: sort_option,
						ascending: sort_ascending,
					},
				)
			}
			_ => Ok(MangaPageResult {
				entries: Vec::new(),
				has_next_page: false,
			}),
		}
	}
}

impl Home for DlsitePlay {
	fn get_home(&self) -> Result<HomeLayout> {
		if !settings::is_logged_in() {
			settings::scrub_legacy_state_if_logged_out();
			return Ok(HomeLayout {
				components: Vec::from([HomeComponent {
					title: Some(String::from("Not Logged In")),
					subtitle: Some(String::from(
						"Log in from the source settings to view your library.",
					)),
					value: HomeComponentValue::empty_scroller(),
				}]),
			});
		}

		let work_types = settings::get_work_type_setting();
		let content_rating_filter = settings_content_rating_to_filter();
		let lang_filter = settings::get_selected_languages();
		let (worknos, sales_dates) = get_or_fetch_worknos(1)?;

		if worknos.is_empty() {
			return Ok(HomeLayout {
				components: Vec::new(),
			});
		}

		// Render placeholder skeletons immediately so the home isn't blank
		// while the (potentially multi-request) works fetch runs.
		send_partial_result(&HomePartialResult::Layout(HomeLayout {
			components: Vec::from([
				HomeComponent {
					title: Some(String::from("Recently Purchased")),
					subtitle: None,
					value: HomeComponentValue::empty_scroller(),
				},
				HomeComponent {
					title: Some(String::from("Recently Released")),
					subtitle: None,
					value: HomeComponentValue::empty_scroller(),
				},
				HomeComponent {
					title: Some(String::from("Recently Read")),
					subtitle: None,
					value: HomeComponentValue::empty_scroller(),
				},
				HomeComponent {
					title: Some(String::from("Library")),
					subtitle: None,
					value: HomeComponentValue::empty_manga_list(),
				},
			]),
		}));

		let resp = play::get_works_chunked(&worknos, |chunk_idx, chunk| {
			if chunk_idx != 0 {
				return;
			}
			let work_refs: Vec<&models::PurchaseWork> = chunk.works.iter().collect();
			let genre_names = resolve_genre_names(&work_refs);
			let series_names = build_series_lookup(&chunk.series);
			let preview_entries = build_recently_purchased_links(
				&chunk.works,
				&work_types,
				&content_rating_filter,
				&lang_filter,
				&sales_dates,
				&genre_names,
				&series_names,
			);
			if preview_entries.is_empty() {
				return;
			}
			send_partial_result(&HomePartialResult::Component(HomeComponent {
				title: Some(String::from("Recently Purchased")),
				subtitle: None,
				value: HomeComponentValue::Scroller {
					entries: preview_entries,
					listing: None,
				},
			}));
		})?;

		// --- Recently Released carousel ---
		// Individual works sorted by regist_date descending, deduplicated by
		// series title_id, top 20.
		let work_refs: Vec<&models::PurchaseWork> = resp.works.iter().collect();
		let genre_names = resolve_genre_names(&work_refs);
		let series_names = build_series_lookup(&resp.series);

		// --- Recently Purchased carousel (authoritative, full library) ---
		let purchased_entries = build_recently_purchased_links(
			&resp.works,
			&work_types,
			&content_rating_filter,
			&lang_filter,
			&sales_dates,
			&genre_names,
			&series_names,
		);
		let purchased_component = if purchased_entries.is_empty() {
			None
		} else {
			Some(HomeComponent {
				title: Some(String::from("Recently Purchased")),
				subtitle: None,
				value: HomeComponentValue::Scroller {
					entries: purchased_entries,
					listing: None,
				},
			})
		};

		// --- Recently Released carousel ---
		// Individual works sorted by regist_date descending, deduplicated by
		// series title_id, top 20.
		let mut recent: Vec<&models::PurchaseWork> = resp
			.works
			.iter()
			.filter(|w| {
				if !work_types.is_empty()
					&& !w
						.work_type
						.as_deref()
						.map(|wt| work_types.iter().any(|t| t == wt))
						.unwrap_or(false)
					{
						return false;
					}
				if !w.matches_content_ratings(&content_rating_filter) {
					return false;
				}
				if !settings::work_matches_languages(&w.workno, &lang_filter) {
					return false;
				}
				true
			})
			.collect();
		recent.sort_by(|a, b| {
			let ad = a.regist_date.as_deref().unwrap_or("");
			let bd = b.regist_date.as_deref().unwrap_or("");
			bd.cmp(ad)
		});

		let mut seen_series: Vec<String> = Vec::new();
		let mut carousel_entries: Vec<Link> = Vec::new();
		for w in &recent {
			if carousel_entries.len() >= 20 {
				break;
			}
			if let Some(ref ws) = w.series {
				if seen_series.contains(&ws.title_id) {
					continue;
				}
				seen_series.push(ws.title_id.clone());
			}
			carousel_entries.push((*w).clone().into_manga(&genre_names, &series_names).into());
		}

		// Stream the Recently Released carousel before the view-history request.
		let released_component = if carousel_entries.is_empty() {
			None
		} else {
			let component = HomeComponent {
				title: Some(String::from("Recently Released")),
				subtitle: None,
				value: HomeComponentValue::Scroller {
					entries: carousel_entries,
					listing: None,
				},
			};
			send_partial_result(&HomePartialResult::Component(component.clone()));
			Some(component)
		};

		// --- Recently Read carousel ---
		// Works sorted by view history accessed_at descending, top 20,
		// respecting work type filter.
		let mut read_entries: Vec<Link> = Vec::new();
		if let Ok(view_hist) = play::get_view_histories() {
			let mut hist_sorted = view_hist;
			hist_sorted.sort_by(|a, b| {
				let aa = a.accessed_at.as_deref().unwrap_or("");
				let ba = b.accessed_at.as_deref().unwrap_or("");
				ba.cmp(aa)
			});
			for entry in &hist_sorted {
				if read_entries.len() >= 20 {
					break;
				}
				if let Some(w) = resp.works.iter().find(|w| w.workno == entry.workno) {
					if !work_types.is_empty()
						&& !w
							.work_type
							.as_deref()
							.map(|wt| work_types.iter().any(|t| t == wt))
							.unwrap_or(false)
						{
							continue;
						}
					if !w.matches_content_ratings(&content_rating_filter) {
						continue;
					}
					if !settings::work_matches_languages(&w.workno, &lang_filter) {
						continue;
					}
					read_entries.push(w.clone().into_manga(&genre_names, &series_names).into());
				}
			}
		}

		// Stream the Recently Read carousel once the view-history request lands.
		let read_component = if read_entries.is_empty() {
			None
		} else {
			let component = HomeComponent {
				title: Some(String::from("Recently Read")),
				subtitle: None,
				value: HomeComponentValue::Scroller {
					entries: read_entries,
					listing: None,
				},
			};
			send_partial_result(&HomePartialResult::Component(component.clone()));
			Some(component)
		};

		// --- Library preview ---
		let sort_option = settings::get_default_sort();
		let sort_ascending = settings::get_default_sort_ascending();
		let library_entries = build_sorted_entries(
			&sales_dates,
			resp,
			None,
			ListFilterParams {
				work_types,
				work_type_exclude: Vec::new(),
				translation_filter: None,
				genre_filter: Vec::new(),
				genre_exclude: Vec::new(),
				content_rating_filter,
				language_filter: lang_filter,
			},
			SortParams {
				option: sort_option,
				ascending: sort_ascending,
			},
		);
		let library_links: Vec<Link> = library_entries
			.into_iter()
			.take(PAGE_SIZE)
			.map(|(_, manga)| manga.into())
			.collect();

		// Stream the Library preview last.
		let library_component = if library_links.is_empty() {
			None
		} else {
			let component = HomeComponent {
				title: Some(String::from("Library")),
				subtitle: None,
				value: HomeComponentValue::MangaList {
					ranking: false,
					page_size: None,
					entries: library_links,
					listing: Some(Listing {
						id: String::from("library"),
						name: String::from("Library"),
						kind: ListingKind::default(),
					}),
				},
			};
			send_partial_result(&HomePartialResult::Component(component.clone()));
			Some(component)
		};

		// Assemble the final layout in display order, dropping empty sections
		// (this also clears any placeholders that produced no results).
		let mut components = Vec::new();
		components.extend(purchased_component);
		components.extend(released_component);
		components.extend(read_component);
		components.extend(library_component);

		if components.is_empty() {
			send_partial_result(&HomePartialResult::Layout(HomeLayout {
				components: Vec::new(),
			}));
		}

		Ok(HomeLayout { components })
	}
}

impl WebLoginHandler for DlsitePlay {
	fn handle_web_login(&self, key: String, cookies: HashMap<String, String>) -> Result<bool> {
		if key != "login" {
			debug_print!("[dlsite-play] web login rejected invalid key `{key}`");
			bail!("Invalid login key: `{key}`");
		}

		// If the user just logged out in Aidoku and reopened Login before the
		// debounced logout notification fired, scrub residual state and
		// fingerprint any prior sessions now so WKWebsiteDataStore's lingering
		// cookie cannot dismiss the WebView.
		if !settings::is_logged_in() {
			settings::scrub_legacy_state_if_logged_out();
		}

		let play_session = cookies
			.get("play_session")
			.map(|s| {
				let t = s.trim();
				t.strip_prefix('"')
					.and_then(|v| v.strip_suffix('"'))
					.unwrap_or(t)
					.trim()
			})
			.filter(|s| !s.is_empty());

		let Some(ps) = play_session else {
			debug_print!(
				"[dlsite-play] web login: missing play_session (count={}), keeping WebView open",
				cookies.len()
			);
			return Ok(false);
		};

		// Aidoku's WebView fires cookiesDidChange continuously. The initial
		// redirect sets an encrypted play_session (Laravel EncryptCookies
		// middleware — value starts with "eyJ", base64 for `{"iv":…`).
		// Returning true here dismisses the WebView, which kills the SPA
		// before it can call /api/authorize to bind the session.
		//
		// Wait for the SPA's /api/authorize to replace the cookie with a
		// plain session ID (~40 chars). Aidoku calls handle_web_login again
		// when the cookie changes.
		if ps.starts_with("eyJ") {
			debug_print!(
				"[dlsite-play] web login: play_session still encrypted ({} chars), waiting for SPA to authorize",
				ps.len()
			);
			return Ok(false);
		}

		// Aidoku logout does not clear WKWebsiteDataStore cookies, so reopening
		// WebView login can immediately fire with the previous expired or
		// logged-out play_session before /login rotates it. Reject unchanged
		// stale sessions so the user can actually re-login.
		if settings::is_rejected_play_session(ps) {
			debug_print!(
				"[dlsite-play] web login: rejecting unchanged stale/expired play_session ({} chars), waiting for fresh session",
				ps.len()
			);
			return Ok(false);
		}

		debug_print!(
			"[dlsite-play] web login accepted count={} session_len={}",
			cookies.len(),
			ps.len(),
		);

		// Aidoku injects cookies from HTTPCookieStorage.shared; do not persist
		// raw bearer session cookies in UserDefaults. Store only SHA-256
		// fingerprints of play_session (both current and WebView-origin) plus
		// the sanitized XSRF-TOKEN header value.
		settings::clear_rejected_play_sessions();
		settings::clear_web_cookies();
		settings::set_current_play_session(ps);
		settings::set_webview_play_session(ps);
		if let Some(raw_xsrf) = cookies
			.iter()
			.find(|(k, _)| k.eq_ignore_ascii_case("XSRF-TOKEN"))
			.map(|(_, v)| {
				let t = v.trim();
				t.strip_prefix('"')
					.and_then(|s| s.strip_suffix('"'))
					.unwrap_or(t)
					.trim()
			})
			.filter(|v| !v.is_empty())
		{
			let decoded = play::percent_decode_cookie_value(raw_xsrf);
			settings::set_xsrf_token(&decoded);
		} else {
			settings::clear_xsrf_token();
		}
		settings::set_logged_in(true);
		settings::clear_cached_worknos();
		settings::clear_cached_page();

		Ok(true)
	}
}

impl NotificationHandler for DlsitePlay {
	fn handle_notification(&self, notification: String) {
		match notification.as_str() {
			"login" if !settings::is_logged_in() => {
				debug_print!(
					"[dlsite-play] logout notification received; clearing auth state and caches"
				);
				settings::handle_logout();
			}
			"fetch_languages" => {
				fetch_all_languages();
			}
			_ => {}
		}
	}
}

impl ImageRequestProvider for DlsitePlay {
	fn get_image_request(&self, url: String, context: Option<PageContext>) -> Result<Request> {
		if !settings::is_logged_in() && (context.is_some() || play::is_play_protected_url(&url)) {
			settings::scrub_legacy_state_if_logged_out();
			bail!("Not logged in. Log in from the source settings to access DLsite Play.");
		}
		play::play_image_get(&url)
	}
}

impl PageImageProcessor for DlsitePlay {
	fn process_page_image(
		&self,
		response: ImageResponse,
		context: Option<PageContext>,
	) -> Result<ImageRef> {
		let Some(ctx) = context else {
			return Ok(response.image);
		};

		if !settings::is_logged_in() && ctx.contains_key("optimized_name") {
			settings::scrub_legacy_state_if_logged_out();
			bail!("Not logged in. Log in from the source settings to access DLsite Play.");
		}

		let is_crypt = ctx
			.get("crypt")
			.map(|s| s.as_str() == "true")
			.unwrap_or(false);
		if !is_crypt {
			return Ok(response.image);
		}

		let opt_name = ctx.get("optimized_name").cloned().unwrap_or_default();
		let width = ctx
			.get("width")
			.and_then(|s| s.parse::<i32>().ok())
			.filter(|&w| w > 0)
			.ok_or_else(|| error!("Missing width metadata for crypt page {}", opt_name))?;
		let height = ctx
			.get("height")
			.and_then(|s| s.parse::<i32>().ok())
			.filter(|&h| h > 0)
			.ok_or_else(|| error!("Missing height metadata for crypt page {}", opt_name))?;

		play::process_crypt_image(response, &ctx, width, height)
	}
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Post view history, but only if enabled and a different work than last time.
fn touch_view_history(workno: &str) {
	if !settings::update_view_history_enabled() {
		return;
	}
	if settings::get_last_viewed_workno().as_deref() == Some(workno) {
		return;
	}
	settings::set_last_viewed_workno(workno);
	let _ = play::post_view_history(workno);
}

/// Split a series chapter key `"{workno}:{internal_key}"` into its components.
/// The workno is the leading segment matching `[A-Z]+[0-9]+` (e.g. `RJ274802`),
/// and the internal key is everything after the first `:` (e.g. `img:root`).
fn split_series_chapter_key(key: &str) -> (&str, &str) {
	// Find the first ':' that follows the workno prefix.
	// Worknos are like RJ274802, BJ295623, VJ01006082 — letters then digits.
	if let Some(pos) = key.find(':') {
		(&key[..pos], &key[pos + 1..])
	} else {
		(key, "")
	}
}

/// Get the cover image URL for a work from the Play API.
fn work_cover_url(workno: &str) -> Option<String> {
	let resp = play::get_works(&[workno.into()]).ok()?;
	resp.works.into_iter().next()?.cover_url()
}

/// Percent-encode a path for use in a DLsite Play URL.
/// Encodes all bytes except unreserved chars (A-Z, a-z, 0-9, `-`, `_`, `.`, `~`).
fn percent_encode_path(s: &str) -> String {
	let mut out = String::new();
	for &b in s.as_bytes() {
		match b {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
				out.push(b as char);
			}
			_ => {
				out.push('%');
				const HEX: &[u8; 16] = b"0123456789ABCDEF";
				out.push(HEX[(b >> 4) as usize] as char);
				out.push(HEX[(b & 0x0f) as usize] as char);
			}
		}
	}
	out
}

/// Build a DLsite Play viewer URL for a specific file within a work.
fn play_viewer_url(workno: &str, file_path: &str) -> String {
	format!(
		"https://play.dlsite.com/work/{}/view/{}",
		workno,
		percent_encode_path(file_path)
	)
}

/// Resolve genre IDs to localized names, using the persistent cache.
/// Fetches only IDs not already in the cache.
fn resolve_genre_names(works: &[&models::PurchaseWork]) -> BTreeMap<u32, String> {
	let mut lookup = BTreeMap::new();

	// Load existing cache
	if let Some(cached) = settings::get_cached_genres() {
		for pair in cached.split('\n') {
			if let Some((id_str, name)) = pair.split_once(':')
				&& let Ok(id) = id_str.parse::<u32>() {
					lookup.insert(id, name.into());
				}
		}
	}

	// Collect IDs we still need to fetch
	let mut missing: Vec<u32> = Vec::new();
	for w in works {
		for gid in &w.genre_ids {
			if !lookup.contains_key(gid) && !missing.contains(gid) {
				missing.push(*gid);
			}
		}
	}

	if missing.is_empty() {
		return lookup;
	}

	// Fetch missing genres
	if let Ok(genres) = play::get_genres(&missing) {
		for g in &genres {
			if let Some(ref name) = g.name {
				lookup.insert(g.id, name.best());
			}
		}

		// Persist updated cache
		let cache_str: String = lookup
			.iter()
			.map(|(id, name)| format!("{}:{}", id, name))
			.collect::<Vec<_>>()
			.join("\n");
		settings::set_cached_genres(&cache_str);
	}

	lookup
}

/// Build a series title_id → name lookup from the top-level series array.
fn build_series_lookup(series: &[models::SeriesInfo]) -> BTreeMap<String, String> {
	let mut map = BTreeMap::new();
	for s in series {
		map.insert(s.title_id.clone(), s.name.clone());
	}
	map
}

/// Build the "Recently Purchased" carousel links: filter by settings, sort by
/// sales date descending, deduplicate by series title_id, top 20.
fn build_recently_purchased_links(
	works: &[models::PurchaseWork],
	work_types: &[String],
	content_rating_filter: &[String],
	language_filter: &[String],
	sales_dates: &BTreeMap<String, String>,
	genre_names: &BTreeMap<u32, String>,
	series_names: &BTreeMap<String, String>,
) -> Vec<Link> {
	let mut purchased: Vec<&models::PurchaseWork> = works
		.iter()
		.filter(|w| {
			if !work_types.is_empty()
				&& !w
					.work_type
					.as_deref()
					.map(|wt| work_types.iter().any(|t| t == wt))
					.unwrap_or(false)
				{
					return false;
				}
			if !w.matches_content_ratings(content_rating_filter) {
				return false;
			}
			if !settings::work_matches_languages(&w.workno, language_filter) {
				return false;
			}
			true
		})
		.collect();
	purchased.sort_by(|a, b| {
		let ad = sales_dates
			.get(&a.workno)
			.map(|s| s.as_str())
			.unwrap_or("");
		let bd = sales_dates
			.get(&b.workno)
			.map(|s| s.as_str())
			.unwrap_or("");
		bd.cmp(ad)
	});

	let mut seen_purchased_series: Vec<String> = Vec::new();
	let mut entries: Vec<Link> = Vec::new();
	for w in &purchased {
		if entries.len() >= 20 {
			break;
		}
		if let Some(ref ws) = w.series {
			if seen_purchased_series.contains(&ws.title_id) {
				continue;
			}
			seen_purchased_series.push(ws.title_id.clone());
		}
		entries.push((*w).clone().into_manga(genre_names, series_names).into());
	}
	entries
}

/// Sort works for volume ordering: by `volume_number` if present, then by
/// `regist_date` as fallback. Works with a volume_number sort before those
/// without.
fn sort_works_by_volume(works: &mut [models::PurchaseWork]) {
	works.sort_by(|a, b| {
		let a_vol = a.series.as_ref().and_then(|s| s.volume_number);
		let b_vol = b.series.as_ref().and_then(|s| s.volume_number);
		match (a_vol, b_vol) {
			(Some(av), Some(bv)) => av.cmp(&bv),
			(Some(_), None) => core::cmp::Ordering::Less,
			(None, Some(_)) => core::cmp::Ordering::Greater,
			(None, None) => {
				let a_date = a.regist_date.as_deref().unwrap_or("");
				let b_date = b.regist_date.as_deref().unwrap_or("");
				a_date.cmp(b_date)
			}
		}
	});
}

/// Check whether a work passes the given filters.
fn work_passes_filter(w: &models::PurchaseWork, filter: &WorkFilterParams<'_>) -> bool {
	if let Some(q) = filter.q_lower {
		let name = w
			.name
			.as_ref()
			.map(|n| n.best())
			.unwrap_or_default()
			.to_lowercase();
		let maker = w
			.maker
			.as_ref()
			.and_then(|m| m.name.as_ref())
			.map(|n| n.best())
			.unwrap_or_default()
			.to_lowercase();
		let raw = filter.q_raw.unwrap_or_default();
		let sname = filter
			.series_name
			.map(|s| s.to_lowercase())
			.unwrap_or_default();
		if !(name.contains(q) || maker.contains(q) || w.workno.contains(raw) || sname.contains(q)) {
			return false;
		}
	}
	if !filter.work_types.is_empty() {
		let wt = w.work_type.as_deref().unwrap_or("");
		if !filter.work_types.iter().any(|t| t == wt) {
			return false;
		}
	}
	if !filter.work_type_exclude.is_empty() {
		let wt = w.work_type.as_deref().unwrap_or("");
		if filter.work_type_exclude.iter().any(|t| t == wt) {
			return false;
		}
	}
	if let Some(tf) = filter.translation_filter {
		let is_translated = w.has_translator();
		match tf {
			"translated" if !is_translated => return false,
			"original" if is_translated => return false,
			_ => {}
		}
	}
	if !filter.genre_filter.is_empty() {
		let has_genre = filter
			.genre_filter
			.iter()
			.all(|gid| w.genre_ids.contains(gid));
		if !has_genre {
			return false;
		}
	}
	if !filter.genre_exclude.is_empty()
		&& filter
			.genre_exclude
			.iter()
			.any(|gid| w.genre_ids.contains(gid))
	{
		return false;
	}
	if !w.matches_content_ratings(filter.content_rating_filter) {
		return false;
	}
	if !settings::work_matches_languages(&w.workno, filter.language_filter) {
		return false;
	}
	true
}

/// Groups works by series, applies filters, sorts, and returns sorted entries.
///
/// This is the core processing logic shared by `get_manga_list_inner` and
/// `get_home`. Accepts pre-fetched data so callers can reuse a single API
/// response for multiple purposes (e.g. carousel + library preview).
fn build_sorted_entries(
	sales_dates: &BTreeMap<String, String>,
	resp: models::WorksResponse,
	query: Option<String>,
	filters: ListFilterParams,
	sort: SortParams,
) -> Vec<(SortKey, Manga)> {
	let ListFilterParams {
		work_types,
		work_type_exclude,
		translation_filter,
		genre_filter,
		genre_exclude,
		content_rating_filter,
		language_filter,
	} = filters;
	let sort_option = sort.option;
	let sort_ascending = sort.ascending;
	let work_refs: Vec<&models::PurchaseWork> = resp.works.iter().collect();
	let genre_names = resolve_genre_names(&work_refs);
	let series_names = build_series_lookup(&resp.series);

	debug_print!(
		"[dlsite-play] build_sorted_entries sort={} ascending={}",
		sort_option as i32,
		sort_ascending
	);

	// Fetch view histories for "recently opened" sort.
	let view_history_map: BTreeMap<String, String> = if sort_option == SortOption::RecentlyOpened {
		play::get_view_histories()
			.unwrap_or_default()
			.into_iter()
			.filter_map(|e| {
				let at = e.accessed_at?;
				Some((e.workno, at))
			})
			.collect()
	} else {
		BTreeMap::new()
	};

	// --- Group works by series title_id ---
	// Insertion order: first occurrence of each title_id / standalone work
	// determines the group's position in the final list.
	let mut group_order: Vec<String> = Vec::new(); // keys in display order
	let mut series_groups: BTreeMap<String, Vec<models::PurchaseWork>> = BTreeMap::new();
	let mut standalone: Vec<(String, models::PurchaseWork)> = Vec::new();

	for w in resp.works {
		if let Some(ref ws) = w.series {
			let tid = ws.title_id.clone();
			if !group_order.contains(&tid) {
				group_order.push(tid.clone());
			}
			series_groups.entry(tid).or_default().push(w);
		} else {
			let key = w.workno.clone();
			if !group_order.contains(&key) {
				group_order.push(key.clone());
			}
			standalone.push((key, w));
		}
	}

	// Sort each series group by volume order
	for works in series_groups.values_mut() {
		sort_works_by_volume(works);
	}

	// Cache series mappings for get_manga_update
	let mut cached_title_ids: Vec<String> = Vec::new();
	for (tid, works) in &series_groups {
		let wids: Vec<String> = works.iter().map(|w| w.workno.clone()).collect();
		settings::set_cached_series_map(tid, &wids);
		cached_title_ids.push(tid.clone());
	}
	settings::set_cached_series_title_ids(&cached_title_ids);

	// --- Build Manga entries with sort keys, applying filters ---
	let q_lower = query.as_ref().map(|q| q.to_lowercase());
	let has_filter = query.is_some()
		|| !work_types.is_empty()
		|| !work_type_exclude.is_empty()
		|| translation_filter.is_some()
		|| !genre_filter.is_empty()
		|| !genre_exclude.is_empty()
		|| !content_rating_filter.is_empty()
		|| !language_filter.is_empty();

	let mut all_entries: Vec<(SortKey, Manga)> = Vec::new();
	let base_filter = WorkFilterParams {
		q_lower: q_lower.as_deref(),
		q_raw: query.as_deref(),
		work_types: &work_types,
		work_type_exclude: &work_type_exclude,
		translation_filter: translation_filter.as_deref(),
		genre_filter: &genre_filter,
		genre_exclude: &genre_exclude,
		content_rating_filter: &content_rating_filter,
		language_filter: &language_filter,
		series_name: None,
	};

	for key in &group_order {
		if let Some(works) = series_groups.get(key.as_str()) {
			// Series group — match if ANY work passes filters
			let derived;
			let sname = match series_names.get(key.as_str()) {
				Some(s) => Some(s.as_str()),
				None => {
					derived = models::derive_series_name(works);
					derived.as_deref()
				}
			};
			if has_filter {
				let series_filter = WorkFilterParams {
					series_name: sname,
					..base_filter
				};
				let any_match = works
					.iter()
					.any(|w| work_passes_filter(w, &series_filter));
				if !any_match {
					continue;
				}
			}
			let name = sname.unwrap_or(key.as_str());
			let earliest_purchase: Option<String> = works
				.iter()
				.filter_map(|w| sales_dates.get(&w.workno))
				.min()
				.cloned();
			let sort_key = build_series_sort_key(works, name, sales_dates, &view_history_map);
			all_entries.push((
				sort_key,
				models::series_manga(key, name, works, &genre_names, earliest_purchase.as_deref()),
			));
		} else if let Some(pos) = standalone.iter().position(|(k, _)| k == key) {
			let (_, w) = &standalone[pos];
			if has_filter && !work_passes_filter(w, &base_filter) {
				continue;
			}
			let sort_key = build_work_sort_key(w, sales_dates, &view_history_map);
			// Move out of standalone to convert
			let (_, w) = standalone.remove(pos);
			let pd = sales_dates.get(&w.workno).map(|s| s.as_str());
			all_entries.push((
				sort_key,
				w.into_manga_with_date(&genre_names, &series_names, pd),
			));
		}
	}

	// --- Sort ---
	apply_sort(&mut all_entries, sort_option, sort_ascending);

	all_entries
}

/// Core listing/search implementation shared by search and listing providers.
///
/// Fetches all works, groups them by series `title_id`, and returns paginated
/// results where each series is a single Manga entry.
fn get_manga_list_inner(
	query: Option<String>,
	page: i32,
	filters: ListFilterParams,
	sort: SortParams,
) -> Result<MangaPageResult> {
	let (worknos, sales_dates) = get_or_fetch_worknos(page)?;

	if worknos.is_empty() {
		return Ok(MangaPageResult {
			entries: Vec::new(),
			has_next_page: false,
		});
	}

	let resp = play::get_works(&worknos)?;
	let all_entries = build_sorted_entries(&sales_dates, resp, query, filters, sort);

	// --- Paginate ---
	let page_idx = (page - 1).max(0) as usize;
	let start = page_idx * PAGE_SIZE;
	let total = all_entries.len();

	if start >= total {
		return Ok(MangaPageResult {
			entries: Vec::new(),
			has_next_page: false,
		});
	}

	let end = (start + PAGE_SIZE).min(total);
	let entries: Vec<Manga> = all_entries
		.into_iter()
		.skip(start)
		.take(end - start)
		.map(|(_, manga)| manga)
		.collect();

	Ok(MangaPageResult {
		entries,
		has_next_page: end < total,
	})
}

/// Build a `SortKey` for a standalone work.
fn build_work_sort_key(
	w: &models::PurchaseWork,
	sales_dates: &BTreeMap<String, String>,
	view_history: &BTreeMap<String, String>,
) -> SortKey {
	SortKey {
		purchase_date: sales_dates.get(&w.workno).cloned().unwrap_or_default(),
		recently_opened: view_history.get(&w.workno).cloned().unwrap_or_default(),
		release_date: w.regist_date.clone().unwrap_or_default(),
		writer_name: w
			.maker
			.as_ref()
			.and_then(|m| m.name.as_ref())
			.map(|n| n.best().to_lowercase())
			.unwrap_or_default(),
		title: w
			.name
			.as_ref()
			.map(|n| n.best().to_lowercase())
			.unwrap_or_default(),
	}
}

/// Build a `SortKey` for a series group.
fn build_series_sort_key(
	works: &[models::PurchaseWork],
	series_name: &str,
	sales_dates: &BTreeMap<String, String>,
	view_history: &BTreeMap<String, String>,
) -> SortKey {
	SortKey {
		purchase_date: works
			.iter()
			.filter_map(|w| sales_dates.get(&w.workno).map(|s| s.as_str()))
			.min()
			.unwrap_or("")
			.into(),
		recently_opened: works
			.iter()
			.filter_map(|w| view_history.get(&w.workno))
			.max()
			.cloned()
			.unwrap_or_default(),
		release_date: works
			.iter()
			.filter_map(|w| w.regist_date.as_deref())
			.min()
			.unwrap_or("")
			.into(),
		writer_name: works
			.first()
			.and_then(|w| w.maker.as_ref())
			.and_then(|m| m.name.as_ref())
			.map(|n| n.best().to_lowercase())
			.unwrap_or_default(),
		title: series_name.to_lowercase(),
	}
}

/// Sort entries by the selected sort option and direction.
fn apply_sort(entries: &mut [(SortKey, Manga)], sort_option: SortOption, ascending: bool) {
	entries.sort_by(|(a, _), (b, _)| {
		let ord = match sort_option {
			SortOption::RecentlyOpened => {
				// Works with view history sort by accessed_at.
				// Works without fall back to purchase date.
				match (a.recently_opened.is_empty(), b.recently_opened.is_empty()) {
					(false, false) => a.recently_opened.cmp(&b.recently_opened),
					(false, true) => core::cmp::Ordering::Greater,
					(true, false) => core::cmp::Ordering::Less,
					(true, true) => a.purchase_date.cmp(&b.purchase_date),
				}
			}
			SortOption::PurchaseDate => a.purchase_date.cmp(&b.purchase_date),
			SortOption::ReleaseDate => a.release_date.cmp(&b.release_date),
			SortOption::WriterCircle => a.writer_name.cmp(&b.writer_name),
			SortOption::Title => a.title.cmp(&b.title),
		};
		if ascending { ord } else { ord.reverse() }
	});
}

/// Convert sales entries into worknos list and sales date map.
fn sales_to_worknos_and_dates(
	sales: Vec<models::SalesEntry>,
) -> (Vec<String>, BTreeMap<String, String>) {
	let mut worknos = Vec::with_capacity(sales.len());
	let mut dates = BTreeMap::new();
	for s in sales {
		if let Some(d) = s.sales_date {
			dates.insert(s.workno.clone(), d);
		}
		worknos.push(s.workno);
	}
	(worknos, dates)
}

/// Fetch (or use cached) full purchase work ID list and sales dates,
/// refreshing on page 1.
fn get_or_fetch_worknos(page: i32) -> Result<(Vec<String>, BTreeMap<String, String>)> {
	debug_print!(
		"[dlsite-play] get_or_fetch_worknos page={} logged_in={}",
		page,
		settings::is_logged_in()
	);
	if !settings::is_logged_in() {
		settings::scrub_legacy_state_if_logged_out();
		debug_print!("[dlsite-play] get_or_fetch_worknos skip: not logged in (Account → Login)");
		return Ok((Vec::new(), BTreeMap::new()));
	}
	if page == 1 {
		let now = current_date();
		let cached = settings::get_cached_worknos();
		let cached_dates = settings::get_cached_sales_dates();
		let fetched_at = settings::get_sales_fetched_at();
		let cache_fresh = fetched_at
			.map(|t| now.saturating_sub(t) < SALES_CACHE_MAX_AGE_SEC)
			.unwrap_or(false);
		if !cached.is_empty() && !cached_dates.is_empty() && cache_fresh {
			debug_print!(
				"[dlsite-play] get_or_fetch_worknos page=1 using sales cache age={}s count={}",
				fetched_at.map(|t| now.saturating_sub(t)).unwrap_or(0),
				cached.len()
			);
			return Ok((cached, cached_dates));
		}

		let sales = play::get_sales()?;
		let (worknos, dates) = sales_to_worknos_and_dates(sales);
		debug_print!("[dlsite-play] refreshed sales list count={}", worknos.len());
		settings::set_cached_worknos(&worknos);
		settings::set_cached_sales_dates(&dates);
		settings::set_sales_fetched_at(now);
		Ok((worknos, dates))
	} else {
		let cached = settings::get_cached_worknos();
		if cached.is_empty() {
			debug_print!("[dlsite-play] cache empty, fetching sales");
			let sales = play::get_sales()?;
			let (worknos, dates) = sales_to_worknos_and_dates(sales);
			debug_print!(
				"[dlsite-play] sales list count={} (was empty cache)",
				worknos.len()
			);
			settings::set_cached_worknos(&worknos);
			settings::set_cached_sales_dates(&dates);
			settings::set_sales_fetched_at(current_date());
			Ok((worknos, dates))
		} else {
			let cached_dates = settings::get_cached_sales_dates();
			debug_print!("[dlsite-play] using cached worknos count={}", cached.len());
			Ok((cached, cached_dates))
		}
	}
}

/// Resolve the language of a single work and cache the result.
/// Empty API results are not cached so region-locked lookups can be retried.
///
/// Cache format: `"CODE:Label"` (e.g. `"JPN:Japanese"`).
///
/// Resolution priority:
/// 1. `translation_info.lang` — authoritative for translations
/// 2. Workno match in `language_editions` — works for originals
/// 3. Single edition — use it
/// 4. No editions — return None (not cached, retryable)
/// 5. Ambiguous editions — default to Japanese
fn get_or_fetch_languages(workno: &str) -> Option<String> {
	if let Some(cached) = settings::get_cached_languages(workno) {
		return Some(cached);
	}
	let result = public::get_language_editions(workno).ok()?;

	let resolved_code;
	if let Some(ref own_lang) = result.own_lang {
		// translation_info.lang is authoritative for translations.
		resolved_code = own_lang.clone();
	} else if let Some(ed) = result.editions.iter().find(|e| e.workno == workno) {
		// Original work — its workno appears in editions.
		resolved_code = ed.lang.clone();
	} else if result.editions.len() == 1 {
		resolved_code = result.editions[0].lang.clone();
	} else if result.editions.is_empty() {
		// No editions found — product may be region-locked or unavailable.
		// Don't cache so the lookup can be retried later.
		return None;
	} else {
		// Ambiguous (multiple editions, no exact match) — default to Japanese.
		resolved_code = String::from("JPN");
	}

	let name = lang_english_name(&resolved_code);
	let value = format!("{}:{}", resolved_code, name);
	settings::set_cached_languages(workno, &value);
	Some(value)
}

/// Resolve the specific language of a purchased work.
/// Returns the human-readable label (e.g. "Japanese", "English").
fn get_work_language(workno: &str) -> Option<String> {
	let raw = get_or_fetch_languages(workno)?;
	// Cache format: "CODE:Label"
	raw.split_once(':').map(|(_, label)| label.into())
}

fn lang_english_name(code: &str) -> &'static str {
	dlsite_common::settings::DlsiteLang::from_api_code(code)
		.map(|l| l.english_name())
		.unwrap_or(match code {
			"ARA" => "Arabic",
			_ => "Other",
		})
}

/// Batch-fetch language editions for all works in the library.
/// Respects rate limits and skips already-cached works.
fn fetch_all_languages() {
	if !settings::is_logged_in() {
		settings::scrub_legacy_state_if_logged_out();
		return;
	}
	let worknos = settings::get_cached_worknos();
	if worknos.is_empty() {
		return;
	}

	set_rate_limit(3, 1, TimeUnit::Seconds);

	let total = worknos.len();
	for (i, workno) in worknos.iter().enumerate() {
		debug_print!(
			"[dlsite-play] Fetching languages ({}/{}): {}",
			i + 1,
			total,
			workno
		);
		let _ = get_or_fetch_languages(workno);
	}

	debug_print!(
		"[dlsite-play] Language fetch complete ({} works processed)",
		total
	);
}

fn extract_language_filter(filters: &[FilterValue]) -> Vec<String> {
	for f in filters {
		if let FilterValue::MultiSelect { id, included, .. } = f
			&& id == "language" && !included.is_empty() {
				return included.clone();
			}
	}
	Vec::new()
}

fn extract_translation_filter(filters: &[FilterValue]) -> Option<String> {
	for f in filters {
		if let FilterValue::Select { id, value } = f
			&& id == "translation" && value != "all" {
				return Some(value.clone());
			}
	}
	None
}

fn extract_genre_filter(filters: &[FilterValue]) -> (Vec<u32>, Vec<u32>) {
	let mut inc = Vec::new();
	let mut exc = Vec::new();
	for f in filters {
		if let FilterValue::MultiSelect {
			id,
			included,
			excluded,
			..
		} = f
			&& id.starts_with("genre_") {
				inc.extend(included.iter().filter_map(|s| s.parse::<u32>().ok()));
				exc.extend(excluded.iter().filter_map(|s| s.parse::<u32>().ok()));
			}
	}
	(inc, exc)
}

fn extract_work_type_filter(filters: &[FilterValue]) -> (Vec<String>, Vec<String>) {
	for f in filters {
		if let FilterValue::MultiSelect {
			id,
			included,
			excluded,
			..
		} = f
			&& id == "work_type" && (!included.is_empty() || !excluded.is_empty()) {
				return (included.clone(), excluded.clone());
			}
	}
	(Vec::new(), Vec::new())
}

/// Extract sort option from filters. Returns `(SortOption, ascending)`.
/// Falls back to settings defaults if no sort filter is present.
fn extract_sort_filter(filters: &[FilterValue]) -> (SortOption, bool) {
	for f in filters {
		if let FilterValue::Sort {
			index, ascending, ..
		} = f
		{
			return (SortOption::from_index(*index), *ascending);
		}
	}
	(
		settings::get_default_sort(),
		settings::get_default_sort_ascending(),
	)
}

fn extract_content_rating_filter(filters: &[FilterValue]) -> Vec<String> {
	for f in filters {
		if let FilterValue::MultiSelect { id, included, .. } = f
			&& id == "content_rating" && !included.is_empty() {
				return included.clone();
			}
	}
	Vec::new()
}

/// Read content rating filter from settings.
fn settings_content_rating_to_filter() -> Vec<String> {
	settings::get_default_content_ratings()
}

register_source!(
	DlsitePlay,
	ListingProvider,
	Home,
	WebLoginHandler,
	NotificationHandler,
	ImageRequestProvider,
	PageImageProcessor
);

#[cfg(test)]
mod tests {
	use super::*;
	use aidoku::alloc::{string::ToString, vec};
	use aidoku_test::aidoku_test;

	// -- split_series_chapter_key tests --

	#[aidoku_test]
	fn split_series_chapter_key_standard() {
		let (workno, key) = split_series_chapter_key("RJ274802:img:root");
		assert_eq!(workno, "RJ274802");
		assert_eq!(key, "img:root");
	}

	#[aidoku_test]
	fn split_series_chapter_key_no_colon() {
		let (workno, key) = split_series_chapter_key("RJ274802");
		assert_eq!(workno, "RJ274802");
		assert_eq!(key, "");
	}

	#[aidoku_test]
	fn split_series_chapter_key_multiple_colons() {
		let (workno, key) = split_series_chapter_key("BJ295623:pdf:path/to/file.pdf#0001");
		assert_eq!(workno, "BJ295623");
		assert_eq!(key, "pdf:path/to/file.pdf#0001");
	}

	// -- percent_encode_path tests --

	#[aidoku_test]
	fn percent_encode_unreserved_chars() {
		assert_eq!(percent_encode_path("abc123"), "abc123");
		assert_eq!(percent_encode_path("file-name_v2.txt"), "file-name_v2.txt");
	}

	#[aidoku_test]
	fn percent_encode_spaces_and_special() {
		assert_eq!(percent_encode_path("hello world"), "hello%20world");
		assert_eq!(percent_encode_path("a/b"), "a%2Fb");
		assert_eq!(percent_encode_path("a+b"), "a%2Bb");
	}

	#[aidoku_test]
	fn percent_encode_empty() {
		assert_eq!(percent_encode_path(""), "");
	}

	// -- play_viewer_url tests --

	#[aidoku_test]
	fn play_viewer_url_simple() {
		let url = play_viewer_url("RJ274802", "images/page1.jpg");
		assert_eq!(
			url,
			"https://play.dlsite.com/work/RJ274802/view/images%2Fpage1.jpg"
		);
	}

	// -- sort_works_by_volume tests --

	#[aidoku_test]
	fn sort_works_by_volume_number() {
		let mut works = vec![
			make_work_with_volume("RJ003", Some(3), None),
			make_work_with_volume("RJ001", Some(1), None),
			make_work_with_volume("RJ002", Some(2), None),
		];
		sort_works_by_volume(&mut works);
		assert_eq!(works[0].workno, "RJ001");
		assert_eq!(works[1].workno, "RJ002");
		assert_eq!(works[2].workno, "RJ003");
	}

	#[aidoku_test]
	fn sort_works_by_volume_with_fallback_to_date() {
		let mut works = vec![
			make_work_with_volume("RJ002", None, Some("2024-02-01")),
			make_work_with_volume("RJ001", None, Some("2024-01-01")),
		];
		sort_works_by_volume(&mut works);
		assert_eq!(works[0].workno, "RJ001");
		assert_eq!(works[1].workno, "RJ002");
	}

	#[aidoku_test]
	fn sort_works_volume_number_before_none() {
		let mut works = vec![
			make_work_with_volume("RJ_no_vol", None, Some("2020-01-01")),
			make_work_with_volume("RJ_vol1", Some(1), None),
		];
		sort_works_by_volume(&mut works);
		assert_eq!(works[0].workno, "RJ_vol1");
		assert_eq!(works[1].workno, "RJ_no_vol");
	}

	// -- work_passes_filter tests --

	fn work_passes_with(
		w: &models::PurchaseWork,
		q_lower: Option<&str>,
		q_raw: Option<&str>,
		work_types: &[String],
		work_type_exclude: &[String],
		translation_filter: Option<&str>,
		genre_filter: &[u32],
		genre_exclude: &[u32],
		content_rating_filter: &[String],
		language_filter: &[String],
		series_name: Option<&str>,
	) -> bool {
		work_passes_filter(
			w,
			&WorkFilterParams {
				q_lower,
				q_raw,
				work_types,
				work_type_exclude,
				translation_filter,
				genre_filter,
				genre_exclude,
				content_rating_filter,
				language_filter,
				series_name,
			},
		)
	}

	#[aidoku_test]
	fn work_passes_filter_no_filters() {
		let w = make_filter_work("RJ001", "Test Work", "MNG", false);
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_query_match_name() {
		let w = make_filter_work("RJ001", "My Great Manga", "MNG", false);
		assert!(work_passes_with(
			&w,
			Some("great"),
			Some("great"),
			&[],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_query_no_match() {
		let w = make_filter_work("RJ001", "My Manga", "MNG", false);
		assert!(!work_passes_with(
			&w,
			Some("zzzzz"),
			Some("zzzzz"),
			&[],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_query_match_workno() {
		let w = make_filter_work("RJ123456", "Title", "MNG", false);
		assert!(work_passes_with(
			&w,
			Some("rj123456"),
			Some("RJ123456"),
			&[],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_work_type() {
		let w = make_filter_work("RJ001", "Test", "MNG", false);
		assert!(work_passes_with(
			&w,
			None,
			None,
			&["MNG".to_string()],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&["CG".to_string()],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_translation() {
		let w_no_trans = make_filter_work("RJ001", "Test", "MNG", false);
		let w_trans = make_filter_work("RJ002", "Test", "MNG", true);

		assert!(work_passes_with(
			&w_trans,
			None,
			None,
			&[],
			&[],
			Some("translated"),
			&[],
			&[],
			&[],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w_no_trans,
			None,
			None,
			&[],
			&[],
			Some("translated"),
			&[],
			&[],
			&[],
			&[],
			None
		));
		assert!(work_passes_with(
			&w_no_trans,
			None,
			None,
			&[],
			&[],
			Some("original"),
			&[],
			&[],
			&[],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w_trans,
			None,
			None,
			&[],
			&[],
			Some("original"),
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_genre() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.genre_ids = vec![100, 200];

		// Work has genre 100 — filter for 100 should pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[100],
			&[],
			&[],
			&[],
			None
		));
		// Work does not have genre 300 — filter for 300 should fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[300],
			&[],
			&[],
			&[],
			None
		));
		// Filter for both 100 and 200 — work has both, should pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[100, 200],
			&[],
			&[],
			&[],
			None
		));
		// Filter for 100 and 300 — work missing 300, should fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[100, 300],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_genre_exclude() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.genre_ids = vec![100, 200];

		// Excluding genre 100 — work has it, should fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[100],
			&[],
			&[],
			None
		));
		// Excluding genre 300 — work doesn't have it, should pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[300],
			&[],
			&[],
			None
		));
		// Excluding 300 and 400 — work has neither, should pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[300, 400],
			&[],
			&[],
			None
		));
		// Excluding 200 and 300 — work has 200, should fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[200, 300],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_work_type_exclude() {
		let w = make_filter_work("RJ001", "Test", "MNG", false);

		// Excluding MNG — work is MNG, should fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&["MNG".to_string()],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
		// Excluding CG — work is MNG, should pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&["CG".to_string()],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_genre_include_and_exclude() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.genre_ids = vec![100, 200, 300];

		// Include 100, exclude 300 — work has both, exclude wins → fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[100],
			&[300],
			&[],
			&[],
			None
		));
		// Include 100, exclude 400 — work passes include and no excluded match → pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[100],
			&[400],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_work_type_include_and_exclude_disjoint() {
		let w = make_filter_work("RJ001", "Test", "MNG", false);

		// Include MNG, exclude CG — work is MNG, not CG → pass
		assert!(work_passes_with(
			&w,
			None,
			None,
			&["MNG".to_string()],
			&["CG".to_string()],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
		// Include MNG, exclude MNG — exclude wins → fail
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&["MNG".to_string()],
			&["MNG".to_string()],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	// -- content rating filter tests --

	#[aidoku_test]
	fn work_passes_filter_content_rating_safe() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = None;
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r18".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r15".into()],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_content_rating_r18() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = Some("R18".into());
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r18".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r15".into()],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_content_rating_r15() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = Some("R15".into());
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r15".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r18".into()],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_content_rating_all() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = Some("R18".into());
		// Empty slice means "All" / no filter
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&[],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_content_rating_case_insensitive() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = Some("r18".into()); // lowercase from API
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["r18".into()],
			&[],
			None
		));
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into()],
			&[],
			None
		));
	}

	#[aidoku_test]
	fn work_passes_filter_content_rating_multi() {
		let mut w = make_filter_work("RJ001", "Test", "MNG", false);
		w.age_category = Some("R15".into());
		// Safe + R-15 selected: R-15 work matches
		assert!(work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into(), "r15".into()],
			&[],
			None
		));
		// Safe + R-18 selected: R-15 work does not match
		assert!(!work_passes_with(
			&w,
			None,
			None,
			&[],
			&[],
			None,
			&[],
			&[],
			&["safe".into(), "r18".into()],
			&[],
			None
		));
	}

	// -- auth, re-login stale-session rejection, and logout cleanup tests --

	fn reset_test_auth_state() {
		settings::clear_auth_state();
		settings::clear_rejected_play_sessions();
	}

	fn make_cookies(pairs: &[(&str, &str)]) -> HashMap<String, String> {
		let mut map = HashMap::new();
		for (k, v) in pairs {
			map.insert((*k).into(), (*v).into());
		}
		map
	}

	#[aidoku_test]
	fn web_login_rejects_encrypted_empty_and_missing_play_session() {
		reset_test_auth_state();
		let source = DlsitePlay::new();

		assert_eq!(
			source
				.handle_web_login("login".into(), make_cookies(&[("XSRF-TOKEN", "tok1")]))
				.unwrap(),
			false
		);
		assert_eq!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[("play_session", "   "), ("XSRF-TOKEN", "tok1")])
				)
				.unwrap(),
			false
		);
		assert_eq!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[("play_session", "eyJpdiI6IjEyMyJ9"), ("XSRF-TOKEN", "tok1")])
				)
				.unwrap(),
			false
		);
		assert!(!settings::is_logged_in());
	}

	#[aidoku_test]
	fn web_login_rejects_expired_play_session_and_accepts_fresh_session() {
		reset_test_auth_state();
		let source = DlsitePlay::new();

		// Complete initial login with session S1.
		let accepted = source
			.handle_web_login(
				"login".into(),
				make_cookies(&[
					("play_session", "expiredSessionToken0001"),
					("XSRF-TOKEN", "tokenOne%3D"),
				]),
			)
			.unwrap();
		assert!(accepted);
		assert!(settings::is_logged_in());
		assert_eq!(settings::get_xsrf_token(), Some("tokenOne=".into()));
		// Raw bearer session cookie must never be stored in plaintext.
		assert_eq!(settings::get_web_cookies(), None);
		let stored_fp = settings::get_current_play_session().unwrap();
		assert!(stored_fp.starts_with("sha256:"));
		assert_ne!(stored_fp, "expiredSessionToken0001");

		// Simulate unrecoverable 401 expiry.
		settings::handle_logout();
		assert!(!settings::is_logged_in());
		assert!(settings::is_rejected_play_session("expiredSessionToken0001"));
		assert!(
			settings::get_rejected_play_sessions()
				.iter()
				.all(|s| s.starts_with("sha256:") && !s.contains("expiredSessionToken0001"))
		);

		// Reopening WebView fires immediately with old WKWebsiteDataStore cookie -> must reject.
		let stale_retry = source
			.handle_web_login(
				"login".into(),
				make_cookies(&[
					("play_session", "expiredSessionToken0001"),
					("XSRF-TOKEN", "tokenOne%3D"),
				]),
			)
			.unwrap();
		assert!(!stale_retry);
		assert!(!settings::is_logged_in());

		// After /login + /api/authorize rotates to a fresh session S2 -> must accept.
		let fresh_login = source
			.handle_web_login(
				"login".into(),
				make_cookies(&[
					("play_session", "freshSessionToken0002"),
					("XSRF-TOKEN", "tokenTwo%2Bval%3D"),
				]),
			)
			.unwrap();
		assert!(fresh_login);
		assert!(settings::is_logged_in());
		assert_eq!(settings::get_xsrf_token(), Some("tokenTwo+val=".into()));
		assert_eq!(
			settings::get_current_play_session(),
			Some(settings::play_session_fingerprint("freshSessionToken0002"))
		);
		assert!(!settings::is_rejected_play_session("expiredSessionToken0001"));
	}

	#[aidoku_test]
	fn web_login_rejects_previous_session_immediately_after_aidoku_logout_before_notification() {
		use aidoku::imports::defaults::{DefaultValue, defaults_set};

		reset_test_auth_state();
		let source = DlsitePlay::new();

		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "priorSession999"),
						("XSRF-TOKEN", "xsrfOld"),
					]),
				)
				.unwrap()
		);
		assert!(settings::is_logged_in());

		// Simulate Aidoku deleting its `"login"` key on logout, before the
		// 500ms debounced notification fires.
		defaults_set("login", DefaultValue::String(String::new()));
		defaults_set("login", DefaultValue::Null);
		assert!(!settings::is_logged_in());

		// Immediate WebView reopen with lingering old cookie must be rejected.
		assert!(
			!source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "priorSession999"),
						("XSRF-TOKEN", "xsrfOld"),
					]),
				)
				.unwrap()
		);
		assert!(!settings::is_logged_in());

		// New session is accepted.
		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "newSession1000"),
						("XSRF-TOKEN", "xsrfNew"),
					]),
				)
				.unwrap()
		);
		assert!(settings::is_logged_in());
		assert_eq!(settings::get_xsrf_token(), Some("xsrfNew".into()));
	}

	#[aidoku_test]
	fn logout_notification_clears_auth_cookies_and_caches() {
		use aidoku::imports::defaults::{DefaultValue, defaults_get, defaults_set};

		reset_test_auth_state();
		let source = DlsitePlay::new();

		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "activeSession123"),
						("XSRF-TOKEN", "xsrfActive%3D"),
					]),
				)
				.unwrap()
		);

		let mut dates = BTreeMap::new();
		dates.insert("RJ001".into(), "2026-01-01 00:00:00".into());
		settings::set_cached_worknos(&["RJ001".into(), "RJ002".into()]);
		settings::set_cached_sales_dates(&dates);
		settings::set_sales_fetched_at(1_700_000_000);
		settings::set_cached_series_map("SRI001", &["RJ001".into()]);
		settings::set_cached_series_title_ids(&["SRI001".into()]);
		settings::set_last_viewed_workno("RJ001");

		// Notification while still logged in must NOT clear auth/caches.
		source.handle_notification("login".into());
		assert!(settings::is_logged_in());
		assert_eq!(settings::get_cached_worknos().len(), 2);
		assert_eq!(settings::get_xsrf_token(), Some("xsrfActive=".into()));

		// Simulate Aidoku SettingView logout: remove `"login"` then fire `"login"` notification.
		defaults_set("login", DefaultValue::String(String::new()));
		defaults_set("login", DefaultValue::Null);
		assert!(!settings::is_logged_in());

		source.handle_notification("login".into());

		assert!(!settings::is_logged_in());
		assert_eq!(defaults_get::<bool>("logged_in"), Some(false));
		assert_eq!(settings::get_web_cookies(), None);
		assert_eq!(settings::get_xsrf_token(), None);
		assert_eq!(settings::get_current_play_session(), None);
		assert_eq!(settings::get_last_viewed_workno(), None);
		assert!(settings::get_cached_worknos().is_empty());
		assert!(settings::get_cached_sales_dates().is_empty());
		assert_eq!(settings::get_sales_fetched_at(), None);
		assert!(settings::get_cached_series_map("SRI001").is_empty());
		assert!(settings::is_rejected_play_session("activeSession123"));
	}

	#[aidoku_test]
	fn authenticated_entry_points_fail_closed_when_logged_out() {
		reset_test_auth_state();
		let source = DlsitePlay::new();
		let manga = Manga {
			key: "RJ123456".into(),
			title: "Test".into(),
			..Default::default()
		};
		let chapter = Chapter {
			key: "img:root".into(),
			..Default::default()
		};

		assert!(source.get_page_list(manga, chapter).is_err());
		assert!(play::get_sales().is_err());
		assert!(play::download_token("RJ123456").is_err());
		assert!(play::post_view_history("RJ123456").is_err());

		// Purchased page image requests (with context or on Play CDN) must fail closed when logged out,
		// while public cover images on img.dlsite.jp remain allowed.
		let mut page_ctx = PageContext::new();
		page_ctx.insert("optimized_name".into(), "page001.webp".into());
		assert!(
			source
				.get_image_request(
					"https://play.dl.dlsite.com/dl/optimized/page001.webp".into(),
					Some(page_ctx.clone())
				)
				.is_err()
		);
		assert!(
			source
				.get_image_request(
					"https://play.dl.dlsite.com/dl/optimized/page001.webp".into(),
					None
				)
				.is_err()
		);
		assert!(
			source
				.get_image_request(
					"https://img.dlsite.jp/modpub/images2/work/doujin/RJ123000/RJ123456_img_main.jpg"
						.into(),
					None
				)
				.is_ok()
		);

		// Non-crypt purchased page processing must also fail closed when logged out.
		const PNG_1X1: &[u8] = &[
			0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
			0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
			0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
			0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
			0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
		];
		let resp = ImageResponse {
			code: 200,
			headers: HashMap::new(),
			request: aidoku::ImageRequest {
				url: Some("https://play.dl.dlsite.com/dl/optimized/page001.webp".into()),
				headers: HashMap::new(),
			},
			image: ImageRef::new(PNG_1X1),
		};
		assert!(source.process_page_image(resp, Some(page_ctx)).is_err());
	}

	#[aidoku_test]
	fn logged_out_entry_scrubs_legacy_v4_web_cookies() {
		reset_test_auth_state();
		let source = DlsitePlay::new();
		dlsite_common::settings::set_web_cookies(
			"XSRF-TOKEN=oldTok; play_session=legacyLoggedOutSession",
		);
		settings::set_cached_worknos(&["RJ999".into()]);

		let layout = source.get_home().unwrap();
		assert_eq!(layout.components.len(), 1);
		assert_eq!(settings::get_web_cookies(), None);
		assert!(settings::get_cached_worknos().is_empty());
		assert!(settings::is_rejected_play_session("legacyLoggedOutSession"));
	}

	#[aidoku_test]
	fn web_login_still_rejects_original_webview_session_after_set_cookie_rotation() {
		reset_test_auth_state();
		let source = DlsitePlay::new();

		// Initial WebView login captures S1 (stored in WKWebsiteDataStore).
		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "webviewSessionS1"),
						("XSRF-TOKEN", "xsrf1"),
					]),
				)
				.unwrap()
		);

		// Simulate URLSession Set-Cookie rotating current_play_session to S2
		// while WKWebsiteDataStore still holds S1.
		settings::set_current_play_session("rotatedSessionS2");

		// Unrecoverable 401 / logout must reject BOTH S1 and S2.
		settings::handle_logout();
		assert!(settings::is_rejected_play_session("webviewSessionS1"));
		assert!(settings::is_rejected_play_session("rotatedSessionS2"));
		assert_eq!(settings::get_webview_play_session(), None);

		// Reopening WebView with lingering S1 from WKWebsiteDataStore must fail.
		assert!(
			!source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "webviewSessionS1"),
						("XSRF-TOKEN", "xsrf1"),
					]),
				)
				.unwrap()
		);
		// Fresh S3 is accepted.
		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "freshSessionS3"),
						("XSRF-TOKEN", "xsrf3"),
					]),
				)
				.unwrap()
		);
		assert!(settings::is_logged_in());
	}

	#[aidoku_test]
	fn logged_out_scrub_wipes_v5_residual_state_and_blocks_fetch_languages() {
		use aidoku::imports::defaults::{DefaultValue, defaults_set};

		reset_test_auth_state();
		let source = DlsitePlay::new();

		assert!(
			source
				.handle_web_login(
					"login".into(),
					make_cookies(&[
						("play_session", "v5SessionA"),
						("XSRF-TOKEN", "v5Xsrf"),
					]),
				)
				.unwrap()
		);
		settings::set_cached_worknos(&["RJ111".into()]);
		settings::set_last_viewed_workno("RJ111");

		// Simulate Aidoku logout without the debounced notification ever firing.
		defaults_set("login", DefaultValue::String(String::new()));
		defaults_set("login", DefaultValue::Null);
		assert!(!settings::is_logged_in());

		// Triggering fetch_languages while logged out must NOT fetch and must scrub residual state.
		source.handle_notification("fetch_languages".into());
		assert_eq!(settings::get_xsrf_token(), None);
		assert_eq!(settings::get_current_play_session(), None);
		assert_eq!(settings::get_webview_play_session(), None);
		assert_eq!(settings::get_last_viewed_workno(), None);
		assert!(settings::get_cached_worknos().is_empty());
		assert!(settings::is_rejected_play_session("v5SessionA"));
	}

	// -- test helpers --

	fn make_work_with_volume(
		workno: &str,
		volume: Option<u32>,
		regist_date: Option<&str>,
	) -> models::PurchaseWork {
		models::PurchaseWork {
			workno: workno.into(),
			name: None,
			name_phonetic: None,
			maker: None,
			translator: None,
			author_name: None,
			work_type: None,
			file_type: None,
			age_category: None,
			dl_format: None,
			site_id: None,
			content_length: None,
			content_count: None,
			content_size: None,
			touch_content_count: None,
			touch_site_id: None,
			os: None,
			work_files: None,
			is_playwork: None,
			downloadable: None,
			encodable: None,
			app_type: None,
			viewer_type: None,
			tags: None,
			regist_date: regist_date.map(|s| s.into()),
			upgrade_date: None,
			sales_date: None,
			genre_ids: Vec::new(),
			series: volume.map(|v| models::WorkSeries {
				title_id: "S001".into(),
				volume_number: Some(v),
			}),
			purchase_type: None,
			download_start_date: None,
		}
	}

	fn make_filter_work(
		workno: &str,
		title: &str,
		work_type: &str,
		has_translator: bool,
	) -> models::PurchaseWork {
		models::PurchaseWork {
			workno: workno.into(),
			name: Some(models::LocalizedName {
				ja_JP: None,
				en_US: Some(title.into()),
				zh_CN: None,
				zh_TW: None,
				ko_KR: None,
				es_ES: None,
				de_DE: None,
				fr_FR: None,
				it_IT: None,
				pt_BR: None,
				id_ID: None,
				vi_VN: None,
				th_TH: None,
				sv_SE: None,
			}),
			name_phonetic: None,
			maker: None,
			translator: if has_translator {
				Some(models::TranslatorInfo {
					id: "t1".into(),
					name: None,
					name_phonetic: None,
				})
			} else {
				None
			},
			author_name: None,
			work_type: Some(work_type.into()),
			file_type: None,
			age_category: None,
			dl_format: None,
			site_id: None,
			content_length: None,
			content_count: None,
			content_size: None,
			touch_content_count: None,
			touch_site_id: None,
			os: None,
			work_files: None,
			is_playwork: None,
			downloadable: None,
			encodable: None,
			app_type: None,
			viewer_type: None,
			tags: None,
			regist_date: None,
			upgrade_date: None,
			sales_date: None,
			genre_ids: Vec::new(),
			series: None,
			purchase_type: None,
			download_start_date: None,
		}
	}
}
