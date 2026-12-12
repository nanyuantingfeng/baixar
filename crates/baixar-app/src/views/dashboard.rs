//! Liquid Glass Dashboard with Hero Metrics, 16-color Mosaic Storage Bar, and Trackers card.

use cpui::{IconName, Scrollbar, Ui};
use baixar_core::{
    CoreCommand, CoreHandle, CoreSnapshot, TurtleMode, format_bytes, format_speed,
    format_speed_limit,
};

use crate::i18n::Strings;
use crate::state::CachedSummary;
use crate::theme::{GlassTokens, PALETTE_16, download_color, upload_color};
use crate::views::glass::{
    PillStyle, glass_badge, glass_card, glass_segmented, hero_metric, meta_summary_pill,
    pill_button, recessed_well, split_metric_unit, squircle_icon, tag_pill,
};
use crate::views::{mosaic_distribution_bar, speed_sparkline};

pub fn render_dashboard(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    summary: &CachedSummary,
    core: &CoreHandle,
    g: &GlassTokens,
    s: Strings,
) {
    let unit = snap.settings.general.byte_unit_system;

    ui.scroll()
        .fill()
        .scrollbar(Scrollbar::Hover)
        .pr(4)
        .children(|ui| {
            ui.column()
                .w_fill()
                .max_w(920)
                .self_center()
                .px(22)
                .pt(18)
                .pb(28)
                .gap(16)
                .children(|ui| {
                    // Page heading.
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            ui.text(s.pick("传输概览", "Transfer Overview"))
                                .text_size(24)
                                .font_bold()
                                .text_color(g.text);
                            ui.text(s.pick(
                                "纯 Rust HTTP (reqwest) + BitTorrent (librqbit) 内置双引擎实时遥测",
                                "Live telemetry from embedded native Rust HTTP + BitTorrent engines",
                            ))
                            .text_size(12)
                            .text_color(g.text_muted);
                        });
                        ui.spacer();
                        if snap.bt_ready {
                            glass_badge(
                                ui,
                                s.pick("引擎就绪", "Engine Ready"),
                                g.success.alpha(0.15),
                                g.success_text,
                            );
                        } else {
                            glass_badge(
                                ui,
                                s.pick("初始化中", "Starting"),
                                g.warning.alpha(0.15),
                                g.warning_text,
                            );
                        }
                    });

                    // Row 1: Three Hero Metric Liquid Glass Cards (Spec §4).
                    let dl_fmt = format_speed(snap.stats.total_download_speed, unit);
                    let (dl_num, dl_unit) = split_metric_unit(&dl_fmt);
                    let ul_fmt = format_speed(snap.stats.total_upload_speed, unit);
                    let (ul_num, ul_unit) = split_metric_unit(&ul_fmt);
                    let total_fmt = format_bytes(snap.transfer.total_downloaded, unit);
                    let (tot_num, tot_unit) = split_metric_unit(&total_fmt);

                    ui.row().w_fill().gap(14).children(|ui| {
                        ui.column().w_fill().children(|ui| {
                            glass_card(ui, g, |ui| {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    squircle_icon(
                                        ui,
                                        PALETTE_16[0],
                                        IconName::DownloadLine,
                                        26.0,
                                        14.0,
                                    );
                                    ui.text(s.pick("当前下载速率", "Download Speed"))
                                        .text_size(12.5)
                                        .font_medium()
                                        .text_color(g.text_muted);
                                });
                                hero_metric(ui, dl_num, dl_unit, download_color(g.dark), g);
                                ui.text(format!(
                                    "{} {} · {} {}",
                                    snap.stats.active_tasks,
                                    s.pick("下载中", "downloading"),
                                    snap.stats.waiting_tasks,
                                    s.pick("排队中", "queued")
                                ))
                                .text_size(11.5)
                                .tabular_nums(true)
                                .text_color(g.text_muted);
                            });
                        });

                        ui.column().w_fill().children(|ui| {
                            glass_card(ui, g, |ui| {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    squircle_icon(
                                        ui,
                                        PALETTE_16[3],
                                        IconName::UploadLine,
                                        26.0,
                                        14.0,
                                    );
                                    ui.text(s.pick("当前上传速率", "Upload Speed"))
                                        .text_size(12.5)
                                        .font_medium()
                                        .text_color(g.text_muted);
                                });
                                hero_metric(ui, ul_num, ul_unit, upload_color(g.dark), g);
                                ui.text(format!(
                                    "{} {} · {} {}",
                                    snap.stats.seeding_tasks,
                                    s.pick("做种中", "seeding"),
                                    s.pick("累计上传", "uploaded"),
                                    format_bytes(snap.transfer.total_uploaded, unit)
                                ))
                                .text_size(11.5)
                                .tabular_nums(true)
                                .text_color(g.text_muted);
                            });
                        });

                        ui.column().w_fill().children(|ui| {
                            glass_card(ui, g, |ui| {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    squircle_icon(
                                        ui,
                                        PALETTE_16[4],
                                        IconName::HardDrive,
                                        26.0,
                                        14.0,
                                    );
                                    ui.text(s.pick("历史累计下载", "All-time Downloaded"))
                                        .text_size(12.5)
                                        .font_medium()
                                        .text_color(g.text_muted);
                                });
                                hero_metric(ui, tot_num, tot_unit, g.text, g);
                                ui.text(format!(
                                    "{} {} · {} {}",
                                    summary.completed_count,
                                    s.pick("已完成", "completed"),
                                    summary.all_count,
                                    s.pick("项总任务", "total tasks")
                                ))
                                .text_size(11.5)
                                .tabular_nums(true)
                                .text_color(g.text_muted);
                            });
                        });
                    });

                    // Row 2: Live Speed Sparkline (Glass-in-Glass) + Speed Limit Control Card.
                    ui.row().w_fill().gap(14).children(|ui| {
                        ui.column().w_fill().children(|ui| {
                            glass_card(ui, g, |ui| {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    ui.text(s.pick("实时带宽曲线", "Live Throughput"))
                                        .text_size(14.5)
                                        .font_semibold()
                                        .text_color(g.text);
                                    ui.spacer();
                                    ui.row().items_center().gap(12).children(|ui| {
                                        legend_dot(
                                            ui,
                                            download_color(g.dark),
                                            s.pick("下载", "Down"),
                                            g,
                                        );
                                        legend_dot(
                                            ui,
                                            upload_color(g.dark),
                                            s.pick("上传", "Up"),
                                            g,
                                        );
                                    });
                                });
                                recessed_well(ui, g, |ui| {
                                    speed_sparkline(ui, &snap.speed_history, 104.0);
                                });
                            });
                        });

                        ui.column().w(248).children(|ui| {
                            glass_card(ui, g, |ui| {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    squircle_icon(ui, PALETTE_16[7], IconName::Zap, 26.0, 14.0);
                                    ui.text(s.pick("带宽限速档位", "Speed Limit"))
                                        .text_size(14.5)
                                        .font_semibold()
                                        .text_color(g.text);
                                    ui.spacer();
                                    tag_pill(ui, s.limit_reason_label(snap.speed_limit.reason), g);
                                });

                                let mut mode = snap.speed_limit.mode;
                                if glass_segmented(
                                    ui,
                                    &mut mode,
                                    &[
                                        (TurtleMode::Off, s.turtle_label(TurtleMode::Off)),
                                        (TurtleMode::On, s.turtle_label(TurtleMode::On)),
                                        (TurtleMode::Auto, s.turtle_label(TurtleMode::Auto)),
                                    ],
                                    g,
                                ) {
                                    core.send(CoreCommand::SetTurtleMode(mode));
                                }

                                recessed_well(ui, g, |ui| {
                                    ui.column().w_fill().gap(5).tabular_nums(true).children(|ui| {
                                        ui.row().w_fill().items_center().children(|ui| {
                                            ui.text(s.pick("下行生效上限", "Down Cap"))
                                                .text_size(12)
                                                .text_color(g.text_muted);
                                            ui.spacer();
                                            ui.text(format_speed_limit(
                                                snap.speed_limit.effective_download,
                                                unit,
                                            ))
                                            .text_size(12)
                                            .mono()
                                            .font_semibold()
                                            .text_color(g.text);
                                        });
                                        ui.row().w_fill().items_center().children(|ui| {
                                            ui.text(s.pick("上行生效上限", "Up Cap"))
                                                .text_size(12)
                                                .text_color(g.text_muted);
                                            ui.spacer();
                                            ui.text(format_speed_limit(
                                                snap.speed_limit.effective_upload,
                                                unit,
                                            ))
                                            .text_size(12)
                                            .mono()
                                            .font_semibold()
                                            .text_color(g.text);
                                        });
                                    });
                                });
                            });
                        });
                    });

                    // Row 3: 16-Color Harmonious Task Storage Distribution Mosaic (Glass-in-Glass, Spec §3.3).
                    if !summary.mosaic_segments.is_empty() {
                        glass_card(ui, g, |ui| {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                ui.text(s.pick("任务容量分布", "Queue Storage Distribution"))
                                    .text_size(14.5)
                                    .font_semibold()
                                    .text_color(g.text);
                                ui.spacer();
                                meta_summary_pill(ui, format_bytes(summary.total_bytes_all, unit), g);
                            });

                            recessed_well(ui, g, |ui| {
                                mosaic_distribution_bar(
                                    ui,
                                    &summary.mosaic_bar_items,
                                    summary.mosaic_total,
                                    20.0,
                                );

                                ui.flow().w_fill().gap_x(14).gap_y(6).children(|ui| {
                                    for (name, bytes, color_idx) in
                                        summary.mosaic_segments.iter().take(6)
                                    {
                                        let col = PALETTE_16[*color_idx % PALETTE_16.len()];
                                        ui.row().items_center().gap(6).children(|ui| {
                                            ui.row().size(9, 9).bg(col).rounded(3);
                                            ui.row().max_w(160).children(|ui| {
                                                ui.text(name)
                                                    .text_size(11.5)
                                                    .text_color(g.text)
                                                    .truncate();
                                            });
                                            ui.text(format_bytes(*bytes, unit))
                                                .text_size(11)
                                                .mono()
                                                .text_color(g.text_muted);
                                        });
                                    }
                                });
                            });
                        });
                    }

                    // Row 4: BitTorrent Trackers Glass Card (Glass-in-Glass).
                    glass_card(ui, g, |ui| {
                        ui.row().w_fill().items_center().gap(10).children(|ui| {
                            squircle_icon(ui, PALETTE_16[1], IconName::Globe, 28.0, 15.0);
                            ui.column().gap(1).children(|ui| {
                                ui.row().items_center().gap(8).children(|ui| {
                                    ui.text("BitTorrent Trackers")
                                        .text_size(14.5)
                                        .font_semibold()
                                        .text_color(g.text);
                                    meta_summary_pill(ui, snap.trackers.len(), g);
                                });
                                ui.text(s.pick(
                                    "自动融合 ngosang / XIU2 公共源与自定义 Tracker",
                                    "Aggregated ngosang / XIU2 public presets and custom trackers",
                                ))
                                .text_size(11.5)
                                .text_color(g.text_muted);
                            });
                            ui.spacer();
                            if pill_button(
                                ui,
                                if snap.tracker_syncing {
                                    s.pick("正在同步…", "Syncing…")
                                } else {
                                    s.pick("立即同步", "Sync Now")
                                },
                                Some(IconName::Refresh),
                                PillStyle::Glass,
                                snap.tracker_syncing,
                                g,
                            ) {
                                core.send(CoreCommand::SyncTrackers);
                            }
                        });

                        if snap.trackers.is_empty() {
                            recessed_well(ui, g, |ui| {
                                ui.text(s.pick(
                                    "尚未同步公共 Tracker 列表，点击右上角“立即同步”拉取最新节点。",
                                    "No public trackers synced yet. Click Sync Now to fetch.",
                                ))
                                .text_size(12.5)
                                .text_color(g.text_muted);
                            });
                        } else {
                            recessed_well(ui, g, |ui| {
                                ui.column().w_fill().gap(6).children(|ui| {
                                    for entry in snap.trackers.iter().take(12) {
                                        ui.row().w_fill().items_center().gap(10).children(|ui| {
                                            ui.text(&entry.url)
                                                .text_size(12)
                                                .mono()
                                                .text_color(g.text)
                                                .truncate();
                                            ui.spacer();
                                            tag_pill(ui, &entry.source, g);
                                        });
                                    }
                                    if snap.trackers.len() > 12 {
                                        ui.text(format!(
                                            "{} {} …",
                                            s.pick("另有", "And"),
                                            snap.trackers.len() - 12
                                        ))
                                        .text_size(11.5)
                                        .mono()
                                        .text_color(g.text_muted);
                                    }
                                });
                            });
                        }
                    });
                });
        });
}

fn legend_dot(ui: &mut Ui<'_>, color: cpui::Color, label: &str, g: &GlassTokens) {
    ui.row().items_center().gap(5).children(|ui| {
        ui.row().size(8, 8).bg(color).rounded_full();
        ui.text(label).text_size(11.5).text_color(g.text_muted);
    });
}
