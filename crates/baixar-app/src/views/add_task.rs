//! Liquid Glass Add Task view (`max-w: 780px`) supporting HTTP/HTTPS, Magnet/InfoHash, cURL & Torrent.

use cpui::{FileDialog, IconName, Scrollbar, Ui};
use baixar_core::{
    ByteUnitSystem, CoreCommand, CoreHandle, CoreSnapshot, CreateHttpTaskRequest,
    CreateMagnetTaskRequest, CreateTorrentTaskRequest, ParsedSourceKind, format_bytes,
};

use crate::i18n::Strings;
use crate::state::{AddTaskDraft, AddTaskTab, parse_kbps_to_bytes};
use crate::theme::{GlassTokens, PALETTE_16};
use crate::views::glass::{
    PillStyle, glass_badge, glass_card, glass_h_divider, glass_segmented, pill_button,
    shorten_home_path, squircle_icon,
};

/// Returns `true` when the user cancels or submits and returns to Downloads.
pub fn render_add_task(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    draft: &mut AddTaskDraft,
    core: &CoreHandle,
    g: &GlassTokens,
    s: Strings,
) -> bool {
    let mut done = false;
    let unit = snap.settings.general.byte_unit_system;

    if let Some([dir]) = ui.file_dialog_result("add_task_save_dir") {
        draft.save_dir = dir.to_string_lossy().into_owned();
    }
    if let Some([path]) = ui.file_dialog_result("add_task_torrent_file") {
        match std::fs::read(path) {
            Ok(bytes) => draft.load_torrent_bytes(bytes),
            Err(err) => draft.torrent_error = Some(err.to_string()),
        }
    }

    let parsed_count = match draft.tab {
        AddTaskTab::Links => draft.parsed_links().len(),
        AddTaskTab::Torrent => usize::from(draft.torrent_bytes.is_some()),
    };

    ui.scroll()
        .fill()
        .scrollbar(Scrollbar::Hover)
        .pr(4)
        .children(|ui| {
            ui.column()
                .w_fill()
                .max_w(740)
                .self_center()
                .px(24)
                .pt(18)
                .pb(28)
                .gap(16)
                .children(|ui| {
                    // Header bar.
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        if pill_button(
                            ui,
                            s.pick("返回队列", "Back"),
                            Some(IconName::ChevronLeft),
                            PillStyle::Glass,
                            false,
                            g,
                        ) {
                            draft.reset_from_settings(&snap.settings);
                            done = true;
                        }
                        ui.text(s.pick("新建下载任务", "New Download Task"))
                            .text_size(22)
                            .font_bold()
                            .text_color(g.text);
                        ui.spacer();
                        glass_segmented(
                            ui,
                            &mut draft.tab,
                            &[
                                (AddTaskTab::Links, s.pick("链接 / 磁力", "Links / Magnet")),
                                (AddTaskTab::Torrent, s.pick("种子文件", "Torrent")),
                            ],
                            g,
                        );
                    });

                    // Main source input card.
                    match draft.tab {
                        AddTaskTab::Links => render_links_card(ui, draft, g, s),
                        AddTaskTab::Torrent => render_torrent_card(ui, draft, unit, g, s),
                    }

                    // Save directory & start mode glass card.
                    glass_card(ui, g, |ui| {
                        ui.row().w_fill().items_center().gap(10).children(|ui| {
                            squircle_icon(ui, PALETTE_16[0], IconName::FolderOpen, 28.0, 15.0);
                            ui.column().gap(1).children(|ui| {
                                ui.text(s.pick("保存位置与启动方式", "Destination & Launch"))
                                    .text_size(14)
                                    .font_semibold()
                                    .text_color(g.text);
                                ui.text(shorten_home_path(&draft.save_dir))
                                    .text_size(11.5)
                                    .text_color(g.text_muted)
                                    .truncate();
                            });
                            ui.spacer();
                            if pill_button(
                                ui,
                                s.pick("选择目录…", "Browse…"),
                                Some(IconName::FolderOpen),
                                PillStyle::Glass,
                                false,
                                g,
                            ) {
                                let mut dlg = FileDialog::open_folder()
                                    .title(s.pick("选择保存目录", "Choose Save Directory"));
                                if !draft.save_dir.is_empty() {
                                    dlg = dlg.directory(&draft.save_dir);
                                }
                                ui.show_file_dialog("add_task_save_dir", dlg);
                            }
                        });

                        ui.text_input(&mut draft.save_dir)
                            .placeholder(s.pick("输入或选择保存路径", "Enter or browse save folder"));

                        if !snap.settings.general.recent_dirs.is_empty() {
                            ui.flow().w_fill().gap(6).children(|ui| {
                                for dir in snap.settings.general.recent_dirs.iter().take(4) {
                                    let short = shorten_home_path(dir);
                                    if pill_button(ui, &short, None, PillStyle::Subtle, false, g) {
                                        draft.save_dir = dir.clone();
                                    }
                                }
                            });
                        }

                        glass_h_divider(ui, g);

                        ui.checkbox(
                            &mut draft.start_paused,
                            s.pick("添加后先保持暂停状态", "Start task paused"),
                        );
                    });

                    // Action footer bar.
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.text(format!(
                            "{}: {}",
                            s.pick("已识别任务数", "Tasks ready"),
                            parsed_count
                        ))
                        .text_size(12)
                        .mono()
                        .tabular_nums(true)
                        .font_medium()
                        .text_color(g.text_muted);

                        ui.spacer();

                        if pill_button(
                            ui,
                            s.pick("取消", "Cancel"),
                            None,
                            PillStyle::Glass,
                            false,
                            g,
                        ) {
                            draft.reset_from_settings(&snap.settings);
                            done = true;
                        }
                        if pill_button(
                            ui,
                            s.pick("开始下载", "Start Download"),
                            Some(IconName::Download),
                            PillStyle::Primary,
                            parsed_count == 0,
                            g,
                        ) {
                            submit_draft(ui, draft, core, &snap.settings, s);
                            done = true;
                        }
                    });
                });
        });

    done
}

fn render_links_card(
    ui: &mut Ui<'_>,
    draft: &mut AddTaskDraft,
    g: &GlassTokens,
    s: Strings,
) {
    glass_card(ui, g, |ui| {
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            squircle_icon(ui, PALETTE_16[6], IconName::Link, 28.0, 15.0);
            ui.column().gap(1).children(|ui| {
                ui.text(s.pick("下载链接 / 磁力 / cURL", "URLs, Magnet, InfoHash, or cURL"))
                    .text_size(14)
                    .font_semibold()
                    .text_color(g.text);
                ui.text(s.pick(
                    "每行一条链接，自动识别 HTTP/HTTPS、magnet:? 与 cURL 请求头",
                    "One per line — auto-detects HTTP/HTTPS, magnet URIs, bare InfoHash & cURL",
                ))
                .text_size(11.5)
                .text_color(g.text_muted);
            });
            ui.spacer();
            if pill_button(
                ui,
                s.pick("粘贴剪贴板", "Paste"),
                Some(IconName::Clipboard),
                PillStyle::Glass,
                false,
                g,
            ) && let Some(clip) = ui.clipboard_text()
            {
                let trimmed = clip.trim();
                if !trimmed.is_empty() {
                    if !draft.urls_text.is_empty() && !draft.urls_text.ends_with('\n') {
                        draft.urls_text.push('\n');
                    }
                    draft.urls_text.push_str(trimmed);
                }
            }
        });

        ui.textarea(&mut draft.urls_text)
            .multiline(5)
            .placeholder("https://example.com/archive.iso\nmagnet:?xt=urn:btih:...");

        let is_single_http = {
            let items = draft.parsed_links();
            items.len() == 1 && items[0].kind == ParsedSourceKind::Http
        };
        if is_single_http {
            ui.column().w_fill().gap(4).children(|ui| {
                ui.text(s.pick("自定义文件名（可选）", "Custom filename (optional)"))
                    .text_size(11.5)
                    .text_color(g.text_muted);
                ui.text_input(&mut draft.filename)
                    .placeholder(s.pick("留空自动识别", "Auto-detect"));
            });
        }

        ui.row().w_fill().items_center().children(|ui| {
            let toggle = if draft.show_advanced {
                s.pick("收起高级选项", "Hide advanced options")
            } else {
                s.pick("高级选项（分片并发、限速、UA、Referer、代理）", "Advanced options")
            };
            if pill_button(
                ui,
                toggle,
                Some(if draft.show_advanced {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                }),
                PillStyle::Subtle,
                false,
                g,
            ) {
                draft.show_advanced = !draft.show_advanced;
            }
        });

        if draft.show_advanced {
            glass_h_divider(ui, g);
            ui.column().w_fill().gap(10).children(|ui| {
                ui.row().w_fill().gap(12).children(|ui| {
                    ui.column().w(130).gap(4).children(|ui| {
                        ui.text(s.pick("HTTP 分片并发数", "HTTP Splits"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        ui.number_input(&mut draft.split, 1..=32);
                    });
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(s.pick("单任务限速 (KB/s)", "Task Speed Cap (KB/s)"))
                            .text_size(11.5)
                            .text_color(g.text_muted);
                        ui.text_input(&mut draft.dl_limit_kbps)
                            .placeholder(s.pick("0 或留空不限速", "0 = unlimited"));
                    });
                });
                ui.text_input(&mut draft.user_agent)
                    .placeholder("User-Agent");
                ui.text_input(&mut draft.referer).placeholder("Referer");
                ui.text_input(&mut draft.cookie).placeholder("Cookie");
                ui.text_input(&mut draft.proxy)
                    .placeholder(s.pick("单任务代理 (http:// / socks5://)", "Per-task proxy URL"));
            });
        }
    });
}

fn render_torrent_card(
    ui: &mut Ui<'_>,
    draft: &mut AddTaskDraft,
    unit: ByteUnitSystem,
    g: &GlassTokens,
    s: Strings,
) {
    glass_card(ui, g, |ui| {
        ui.row().w_fill().items_center().gap(10).children(|ui| {
            squircle_icon(ui, PALETTE_16[3], IconName::FilePlus, 28.0, 15.0);
            ui.column().gap(1).children(|ui| {
                ui.text(s.pick("BitTorrent 种子文件", "BitTorrent File"))
                    .text_size(14)
                    .font_semibold()
                    .text_color(g.text);
                ui.text(s.pick(
                    "选择本地 .torrent 文件，或直接拖拽到窗口任意位置",
                    "Choose a local .torrent file or drop it anywhere onto the window",
                ))
                .text_size(11.5)
                .text_color(g.text_muted);
            });
            ui.spacer();
            if pill_button(
                ui,
                s.pick("选择 .torrent…", "Choose .torrent…"),
                Some(IconName::FilePlus),
                PillStyle::Primary,
                false,
                g,
            ) {
                let dlg = FileDialog::open_file()
                    .title(s.pick("打开种子文件", "Open Torrent File"))
                    .filter("BitTorrent", &["torrent"]);
                ui.show_file_dialog("add_task_torrent_file", dlg);
            }
        });

        if let Some(err) = &draft.torrent_error {
            ui.text(err).text_size(12).text_color(g.danger);
        }

        if let Some(preview) = draft.torrent_preview.as_ref() {
            let selected_files = &mut draft.torrent_selected_files;
            glass_h_divider(ui, g);

            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(&preview.name)
                    .text_size(13.5)
                    .font_semibold()
                    .text_color(g.text)
                    .truncate();
                ui.spacer();
                if preview.is_private {
                    glass_badge(
                        ui,
                        s.pick("私有种子", "Private"),
                        g.warning.alpha(0.15),
                        g.warning_text,
                    );
                }
                glass_badge(
                    ui,
                    format_bytes(preview.total_size, unit),
                    g.primary.alpha(0.14),
                    g.primary,
                );
            });

            ui.row().w_fill().items_center().gap(6).children(|ui| {
                ui.text(format!(
                    "{}: {}/{}",
                    s.pick("已选文件", "Selected files"),
                    selected_files.len(),
                    preview.files.len()
                ))
                .text_size(12)
                .text_color(g.text_muted);
                ui.spacer();
                if pill_button(ui, s.pick("全选", "All"), None, PillStyle::Subtle, false, g) {
                    *selected_files = preview.files.iter().map(|f| f.index).collect();
                }
                if pill_button(ui, s.pick("反选", "Invert"), None, PillStyle::Subtle, false, g) {
                    let all: std::collections::HashSet<usize> =
                        preview.files.iter().map(|f| f.index).collect();
                    *selected_files = all.difference(selected_files).copied().collect();
                }
            });

            ui.scroll()
                .w_fill()
                .h(180)
                .scrollbar(Scrollbar::Hover)
                .gap(4)
                .children(|ui| {
                    for file in &preview.files {
                        ui.key(file.index, |ui| {
                            ui.row().w_fill().items_center().gap(6).children(|ui| {
                                let mut checked = selected_files.contains(&file.index);
                                if ui.checkbox(&mut checked, &file.path).changed() {
                                    if checked {
                                        selected_files.insert(file.index);
                                    } else {
                                        selected_files.remove(&file.index);
                                    }
                                }
                                ui.spacer();
                                ui.text(format_bytes(file.size, unit))
                                    .text_size(11.5)
                                    .text_color(g.text_muted);
                            });
                        });
                    }
                });
        }
    });
}

fn submit_draft(
    ui: &mut Ui<'_>,
    draft: &mut AddTaskDraft,
    core: &CoreHandle,
    settings: &baixar_core::AppSettings,
    s: Strings,
) {
    let save_dir = if draft.save_dir.trim().is_empty() {
        None
    } else {
        Some(draft.save_dir.trim().to_string())
    };

    match draft.tab {
        AddTaskTab::Links => {
            let items = draft.parsed_links().to_vec();
            let single = items.len() == 1;
            let dl_limit = parse_kbps_to_bytes(&draft.dl_limit_kbps);
            for item in items {
                match item.kind {
                    ParsedSourceKind::Http => {
                        core.send(CoreCommand::AddHttp(CreateHttpTaskRequest {
                            url: item.uri,
                            save_dir: save_dir.clone(),
                            filename: if single && !draft.filename.trim().is_empty() {
                                Some(draft.filename.trim().to_string())
                            } else {
                                item.filename
                            },
                            headers: item.headers,
                            user_agent: if !draft.user_agent.trim().is_empty() {
                                Some(draft.user_agent.trim().to_string())
                            } else {
                                item.user_agent
                            },
                            referer: if !draft.referer.trim().is_empty() {
                                Some(draft.referer.trim().to_string())
                            } else {
                                item.referer
                            },
                            cookie: if !draft.cookie.trim().is_empty() {
                                Some(draft.cookie.trim().to_string())
                            } else {
                                item.cookie
                            },
                            proxy: if !draft.proxy.trim().is_empty() {
                                Some(draft.proxy.trim().to_string())
                            } else {
                                item.proxy
                            },
                            split: Some(draft.split.clamp(1, 32)),
                            dl_limit,
                            start_paused: draft.start_paused,
                        }));
                    }
                    ParsedSourceKind::Magnet => {
                        core.send(CoreCommand::AddMagnet(CreateMagnetTaskRequest {
                            magnet_uri: item.uri,
                            save_dir: save_dir.clone(),
                            start_paused: draft.start_paused,
                        }));
                    }
                }
            }
            ui.toast(s.pick("已添加下载任务", "Download task added"))
                .success();
        }
        AddTaskTab::Torrent => {
            if let Some(bytes) = draft.torrent_bytes.take() {
                let selected: Option<Vec<usize>> = if let Some(preview) = &draft.torrent_preview
                    && draft.torrent_selected_files.len() < preview.files.len()
                    && !draft.torrent_selected_files.is_empty()
                {
                    let mut list: Vec<usize> =
                        draft.torrent_selected_files.iter().copied().collect();
                    list.sort_unstable();
                    Some(list)
                } else {
                    None
                };
                core.send(CoreCommand::AddTorrent(CreateTorrentTaskRequest {
                    torrent_bytes: bytes,
                    save_dir,
                    selected_files: selected,
                    start_paused: draft.start_paused,
                }));
                ui.toast(s.pick("已添加种子任务", "Torrent task added"))
                    .success();
            }
        }
    }

    draft.reset_from_settings(settings);
}
