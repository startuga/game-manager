//! The Upscalers tab's `Downloaded versions` sub-view: the vendor DLL version library and local
//! cache.
//!
//! Top toolbar card holds vendor filter pills (`[ All | NVIDIA | AMD | Intel ]`), `Refresh list`,
//! `Open cache folder`, and cache totals. Below it sits one clean card per filtered upscaler kind
//! (auto-expanded when filtered to a single vendor, foldable when viewing `All`), listing versions
//! newest first with cached/download size, a per-game usage chip (whose tooltip names the actual
//! games), and `Download` or `Delete`. Deleting is always safe: every game keeps its own swapped
//! copy.

use crate::ui::el::{Align, Edges, El, col, row, text};
use crate::ui::theme::{self, glyph as g};
use crate::ui::widgets::{
    busy_width, card, card_header_with, chip, divider, fold_header, folder_button, hint,
    icon_text_button, remove_button, segmented, working, working_button,
};
use crate::upscalers_view::{UpscalerLibrary, UpscalerMessage, megabytes};
use crate::{GameManager, Message};
use gm_core::mods::upscalers::{Available, Kind};
use gm_core::pc::GpuVendor;

/// How far a version's row is indented: past its kind's chevron, under its name.
const VERSION_INDENT: f32 = 30.0;
/// Fixed right-hand column width for each version's Download / Delete control.
const ACTION_COL_WIDTH: f32 = 140.0;

impl GameManager {
    /// Sub-View B (`Downloaded versions`): toolbar card with vendor filter pills + cache controls,
    /// followed by one card per matching upscaler kind.
    pub(crate) fn versions_page(&self) -> El<Message> {
        let library = match &self.upscalers.library {
            Some(Ok(library)) => Some(library),
            _ => None,
        };
        let summary = library.map_or_else(
            || "Loading version catalog and local cache…".to_owned(),
            |library| {
                format!(
                    "{} downloaded · {}",
                    library.downloaded.len(),
                    megabytes(library.total_downloaded_bytes())
                )
            },
        );
        let refresh = if self.upscalers.library_pending {
            working_button()
        } else {
            busy_width(icon_text_button(g::REFRESH, "Refresh list"))
                .enabled(self.upscalers.download.is_none())
                .tooltip("Ask NVIDIA's, AMD's and Intel's repositories for new versions")
                .on_click(UpscalerMessage::Refresh.into())
        };
        let vendor_filter = self.upscalers.vendor_filter;
        let filters = segmented(vec![
            (
                "All",
                vendor_filter.is_none(),
                UpscalerMessage::VendorFilter(None).into(),
            ),
            (
                "NVIDIA",
                vendor_filter == Some(GpuVendor::Nvidia),
                UpscalerMessage::VendorFilter(Some(GpuVendor::Nvidia)).into(),
            ),
            (
                "AMD",
                vendor_filter == Some(GpuVendor::Amd),
                UpscalerMessage::VendorFilter(Some(GpuVendor::Amd)).into(),
            ),
            (
                "Intel",
                vendor_filter == Some(GpuVendor::Intel),
                UpscalerMessage::VendorFilter(Some(GpuVendor::Intel)).into(),
            ),
        ]);

        let mut toolbar_rows = vec![
            card_header_with(
                g::DOWNLOAD,
                theme::cyan(),
                "Downloaded versions",
                Some(hint(summary)),
                vec![
                    refresh,
                    folder_button("Open cache folder")
                        .on_click(UpscalerMessage::OpenCacheFolder.into()),
                ],
            ),
            divider(),
            filters,
            hint(
                "Official builds from NVIDIA, AMD and Intel GitHub repositories, each verified for \
                 a valid vendor signature. Games keep their own swapped copies, so deleting from \
                 the cache is always safe.",
            ),
        ];
        if let Some(library) = library
            && !library.failed.is_empty()
        {
            toolbar_rows.push(hint(format!(
                "Some versions could not be listed: {}",
                library.failed.join("; ")
            )));
        }

        let mut blocks = vec![card(toolbar_rows)];
        match (&self.upscalers.library, library) {
            (_, Some(library)) => {
                for kind in
                    library.catalog.kinds.iter().filter(|kind| {
                        vendor_filter.is_none_or(|vendor| kind.gpu_vendor() == vendor)
                    })
                {
                    blocks.push(self.kind_section(library, kind));
                }
            }
            (Some(Err(error)), None) => {
                blocks.push(card([hint(format!(
                    "The versions could not be read: {error}"
                ))]));
            }
            _ => blocks.push(working("Listing the versions…")),
        }
        col(blocks).gap(theme::space::L)
    }

    /// A kind's card: a fold header with vendor tint chip, then its versions newest first.
    fn kind_section(&self, library: &UpscalerLibrary, kind: &Kind) -> El<Message> {
        let versions = library.versions.get(&kind.id).map_or_default(Vec::as_slice);
        let downloaded = versions
            .iter()
            .filter(|available| {
                library
                    .downloaded(&kind.id, &available.version.to_string())
                    .is_some()
            })
            .count();
        let unfolded = self.upscalers.unfolded.contains(&kind.id);
        let vendor_tint = match kind.gpu_vendor() {
            GpuVendor::Nvidia => theme::green(),
            GpuVendor::Amd => theme::red(),
            GpuVendor::Intel => theme::blue(),
            GpuVendor::Other => theme::slate(),
        };
        let header = fold_header(
            unfolded,
            col([
                text(kind.name.as_str())
                    .text_size(theme::TEXT_SUBTITLE)
                    .bold(),
                hint(format!("{} versions · {downloaded} cached", versions.len())),
            ])
            .gap(theme::space::XXS)
            .fill_width(),
            Some(chip(kind.vendor.as_str(), vendor_tint)),
            UpscalerMessage::KindToggled(kind.id.clone()).into(),
        )
        .name(kind.name.as_str());
        let mut lines = vec![header];
        if unfolded {
            if versions.is_empty() {
                lines.push(hint("No version listed."));
            }
            lines.extend(
                versions
                    .iter()
                    .map(|available| self.version_row(library, kind, available)),
            );
        }
        card(lines).gap(theme::space::XS)
    }

    /// One version: its label, cached/download status, games using it (with a tooltip naming
    /// them), and Download or Delete.
    fn version_row(
        &self,
        library: &UpscalerLibrary,
        kind: &Kind,
        available: &Available,
    ) -> El<Message> {
        let version = available.version.to_string();
        let cached = library.downloaded(&kind.id, &version);
        let used_games: Vec<String> = self
            .mods
            .games
            .iter()
            .filter(|(_, entry)| {
                entry
                    .upscalers
                    .iter()
                    .any(|swap| swap.kind == kind.id && swap.installed.version == version)
            })
            .map(|(id, _)| {
                self.games
                    .iter()
                    .find(|game| game.id == *id)
                    .map_or_else(|| id.clone(), |game| game.name.clone())
            })
            .collect();

        let status_el = match cached {
            Some(cached) => chip(
                format!("Cached · {}", megabytes(cached.size)),
                theme::green(),
            ),
            None => match available.asset {
                Some((_, size)) => hint(format!("{} download", megabytes(size))),
                None => hint("Not downloaded"),
            },
        };
        let mut meta = vec![status_el];
        if !used_games.is_empty() {
            let label = if used_games.len() == 1 {
                "in 1 game".to_owned()
            } else {
                format!("in {} games", used_games.len())
            };
            meta.push(
                chip(label, theme::accent()).tooltip(format!("Used by: {}", used_games.join(", "))),
            );
        }

        let label = match cached.and_then(|c| c.dll_version.as_deref()) {
            Some(dll) => format!("{version} (DLL {dll})"),
            None => version.clone(),
        };
        let running = self.upscalers.download.as_ref() == Some(&(kind.id.clone(), version.clone()));
        let action = if running {
            working("Downloading…")
        } else if cached.is_some() {
            remove_button(format!("Delete {} {version}", kind.name))
                .enabled(self.upscalers.download.is_none())
                .tooltip("Delete it from the cache; games using it keep their own copy")
                .on_click(UpscalerMessage::Delete(kind.id.clone(), version.clone()).into())
        } else {
            icon_text_button(g::DOWNLOAD, "Download")
                .enabled(self.upscalers.download.is_none())
                .name(format!("Download {} {version}", kind.name))
                .on_click(UpscalerMessage::Download(kind.id.clone(), version.clone()).into())
        };
        row([
            text(label).fill_width(),
            row(meta).gap(theme::space::S),
            row([action]).width(ACTION_COL_WIDTH).justify(Align::End),
        ])
        .gap(theme::space::M)
        .padding(Edges::new(
            VERSION_INDENT,
            theme::space::XXS,
            theme::space::XS,
            theme::space::XXS,
        ))
    }
}
