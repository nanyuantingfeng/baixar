//! Liquid Glass Notification Center (`max-w: 860px`) with semantic squircle icons.

use chrono::{Local, TimeZone};
use cpui::{IconName, Scrollbar, Ui};
use baixar_core::{CoreCommand, CoreHandle, CoreSnapshot, NotificationKind};

use crate::i18n::Strings;
use crate::state::CachedSummary;
use crate::theme::{GlassTokens, PALETTE_16};
use crate::views::glass::{PillStyle, glass_card, pill_button, squircle_icon};

/// Returns `Some(task_id)` when the user clicks to inspect a referenced task.
pub fn render_notifications(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    summary: &CachedSummary,
    core: &CoreHandle,
    g: &GlassTokens,
    s: Strings,
) -> Option<String> {
    let mut inspect_task: Option<String> = None;

    ui.scroll()
        .fill()
        .scrollbar(Scrollbar::Hover)
        .pr(4)
        .children(|ui| {
            ui.column()
                .w_fill()
                .max_w(760)
                .self_center()
                .px(24)
                .pt(18)
                .pb(28)
                .gap(14)
                .children(|ui| {
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            ui.text(s.pick("通知中心", "Notifications"))
                                .text_size(24)
                                .font_bold()
                                .text_color(g.text);
                            ui.text(format!(
                                "{} {} · {} {}",
                                snap.notifications.len(),
                                s.pick("条记录", "total"),
                                snap.unread_notifications,
                                s.pick("条未读", "unread")
                            ))
                            .text_size(12)
                            .tabular_nums(true)
                            .text_color(g.text_muted);
                        });
                        ui.spacer();
                        if pill_button(
                            ui,
                            s.pick("全部已读", "Mark all read"),
                            Some(IconName::Check),
                            PillStyle::Glass,
                            snap.unread_notifications == 0,
                            g,
                        ) {
                            core.send(CoreCommand::MarkAllNotificationsRead);
                        }
                        if pill_button(
                            ui,
                            s.pick("清空记录", "Clear"),
                            Some(IconName::Trash),
                            PillStyle::Subtle,
                            snap.notifications.is_empty(),
                            g,
                        ) {
                            core.send(CoreCommand::ClearNotifications);
                        }
                    });

                    if snap.notifications.is_empty() {
                        ui.column()
                            .w_fill()
                            .py(64)
                            .center()
                            .gap(10)
                            .children(|ui| {
                                squircle_icon(ui, g.neutral, IconName::Bell, 44.0, 22.0);
                                ui.text(s.pick("暂无通知记录", "All Caught Up"))
                                    .text_size(16)
                                    .font_semibold()
                                    .text_color(g.text);
                                ui.text(s.pick(
                                    "下载完成、失败或 Tracker 同步消息会显示在这里",
                                    "Download completions, errors, and sync notices appear here",
                                ))
                                .text_size(12.5)
                                .text_color(g.text_muted);
                            });
                    } else {
                        ui.column().w_fill().gap(10).children(|ui| {
                            for item in snap.notifications.iter() {
                                ui.key(&item.id, |ui| {
                                    let (icon, badge_col) = match item.kind {
                                        NotificationKind::TaskComplete => {
                                            (IconName::Success, PALETTE_16[4])
                                        }
                                        NotificationKind::TaskError => {
                                            (IconName::Error, PALETTE_16[5])
                                        }
                                        NotificationKind::Warning => {
                                            (IconName::Warning, PALETTE_16[7])
                                        }
                                        NotificationKind::Info => (IconName::Info, PALETTE_16[0]),
                                    };

                                    let time_str = Local
                                        .timestamp_millis_opt(item.created_at)
                                        .single()
                                        .map(|dt| dt.format("%m-%d %H:%M").to_string())
                                        .unwrap_or_default();

                                    glass_card(ui, g, |ui| {
                                        ui.row().w_fill().items_center().gap(12).children(|ui| {
                                            squircle_icon(ui, badge_col, icon, 28.0, 15.0);
                                            ui.column().w_fill().gap(3).children(|ui| {
                                                ui.row()
                                                    .w_fill()
                                                    .items_center()
                                                    .gap(8)
                                                    .children(|ui| {
                                                        ui.text(&item.title)
                                                            .text_size(13.5)
                                                            .font_semibold()
                                                            .text_color(g.text)
                                                            .truncate();
                                                        ui.spacer();
                                                        ui.text(time_str)
                                                            .text_size(11)
                                                            .mono()
                                                            .tabular_nums(true)
                                                            .text_color(g.text_muted);
                                                    });
                                                ui.text(&item.body)
                                                    .text_size(12)
                                                    .text_color(g.text_muted);
                                            });
                                            if let Some(tid) = &item.task_id
                                                && summary.task_ids.contains(tid)
                                                && pill_button(
                                                    ui,
                                                    s.pick("查看详情", "Inspect"),
                                                    None,
                                                    PillStyle::Glass,
                                                    false,
                                                    g,
                                                )
                                            {
                                                inspect_task = Some(tid.clone());
                                            }
                                        });
                                    });
                                });
                            }
                        });
                    }
                });
        });

    inspect_task
}
