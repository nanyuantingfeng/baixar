//! Liquid Glass Downloads view with Batch Action Toolbar, expandable rows, and tri-state selection.

use std::collections::{HashMap, HashSet};

use cpui::{CursorIcon, IconName, Scrollbar, Ui};
use baixar_core::{
    ByteUnitSystem, CoreCommand, CoreHandle, CoreSnapshot, DownloadTask, TaskStatus, TaskType,
    format_bytes, format_eta, format_speed, open_task_file, reveal_in_file_manager,
};

use crate::i18n::Strings;
use crate::state::{DeleteConfirmState, DownloadsViewCache, TaskFilter, TaskSort};
use crate::theme::{
    GlassTokens, download_color, status_bar_color, task_visual_badge, upload_color,
};
use crate::views::glass::{
    PillStyle, TriState, glass_badge, glass_h_divider, glass_segmented, glass_v_divider,
    inset_divider, mini_icon_btn, pill_button, recessed_well, shorten_home_path, squircle_icon,
    tag_pill, tri_checkbox,
};
use crate::views::{progress_bar, speed_sparkline};

pub struct DownloadsActions {
    pub open_add_task: bool,
    pub request_delete: Option<DeleteConfirmState>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_downloads(
    ui: &mut Ui<'_>,
    snap: &CoreSnapshot,
    core: &CoreHandle,
    filter: TaskFilter,
    sort: &mut TaskSort,
    search: &mut String,
    cache: &mut DownloadsViewCache,
    selected_ids: &mut HashSet<String>,
    expanded_rows: &mut HashSet<String>,
    bt_file_drafts: &mut HashMap<String, HashSet<usize>>,
    g: &GlassTokens,
    s: Strings,
) -> DownloadsActions {
    let mut actions = DownloadsActions {
        open_add_task: false,
        request_delete: None,
    };

    let unit = snap.settings.general.byte_unit_system;
    cache.sync_from(snap, filter, *sort, search);

    let filtered_len = cache.indices.len();
    let total_visible_bytes = cache.total_visible_bytes;
    let visible_selected_count = if selected_ids.is_empty() {
        0
    } else {
        cache
            .indices
            .iter()
            .filter(|&&i| selected_ids.contains(&snap.tasks[i].id))
            .count()
    };

    let all_tri = if filtered_len == 0 || visible_selected_count == 0 {
        TriState::Unchecked
    } else if visible_selected_count == filtered_len {
        TriState::Checked
    } else {
        TriState::Indeterminate
    };

    let any_expanded = !expanded_rows.is_empty()
        && cache
            .indices
            .iter()
            .any(|&i| expanded_rows.contains(&snap.tasks[i].id));

    let (page_title, page_desc) = match filter {
        TaskFilter::All => (
            s.pick("全部下载", "All Downloads"),
            format!(
                "{} {} · {}",
                filtered_len,
                s.pick("项任务", "tasks"),
                format_bytes(total_visible_bytes, unit)
            ),
        ),
        TaskFilter::Active => (
            s.pick("进行中", "Active Transfers"),
            format!(
                "{} {} · ↓ {} ↑ {}",
                filtered_len,
                s.pick("项活跃", "active"),
                format_speed(snap.stats.total_download_speed, unit),
                format_speed(snap.stats.total_upload_speed, unit)
            ),
        ),
        TaskFilter::Completed => (
            s.pick("已完成", "Completed"),
            format!(
                "{} {} · {}",
                filtered_len,
                s.pick("项已完成", "completed"),
                format_bytes(total_visible_bytes, unit)
            ),
        ),
        TaskFilter::Error => (
            s.pick("异常任务", "Failed & Attention"),
            format!(
                "{} {}",
                filtered_len,
                s.pick("项需要检查或重试", "tasks need attention")
            ),
        ),
    };

    ui.column().fill().gap(12).children(|ui| {
        // Page header + search bar.
        ui.row().w_fill().items_center().gap(12).children(|ui| {
            ui.column().gap(2).children(|ui| {
                ui.text(page_title)
                    .text_size(22)
                    .font_bold()
                    .text_color(g.text);
                ui.text(page_desc)
                    .text_size(12)
                    .mono()
                    .tabular_nums(true)
                    .text_color(g.text_muted);
            });

            ui.spacer();

            ui.row().w(210).children(|ui| {
                ui.text_input(search)
                    .placeholder(s.pick("搜索文件名、路径、链接…", "Search name, path, URL…"))
                    .icon(IconName::Search)
                    .clearable()
                    .small();
            });
        });

        // Live sparkline glass strip when transfers are active.
        if snap.stats.active_tasks > 0
            || snap.stats.seeding_tasks > 0
            || snap.stats.total_download_speed > 0
            || snap.stats.total_upload_speed > 0
        {
            ui.column()
                .w_fill()
                .px(14)
                .py(10)
                .gap(6)
                .bg(g.card_bg)
                .border(1, g.card_border)
                .rounded(12)
                .children(|ui| {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .gap(12)
                        .tabular_nums(true)
                        .children(|ui| {
                            ui.text(format!(
                                "↓ {}",
                                format_speed(snap.stats.total_download_speed, unit)
                            ))
                            .text_size(12.5)
                            .mono()
                            .font_semibold()
                            .text_color(download_color(g.dark));
                            ui.text(format!(
                                "↑ {}",
                                format_speed(snap.stats.total_upload_speed, unit)
                            ))
                            .text_size(12.5)
                            .mono()
                            .font_semibold()
                            .text_color(upload_color(g.dark));
                            ui.spacer();
                            ui.text(format!(
                                "{} {} · {} {}",
                                snap.stats.active_tasks,
                                s.pick("下载中", "downloading"),
                                snap.stats.seeding_tasks,
                                s.pick("做种中", "seeding")
                            ))
                            .text_size(11.5)
                            .mono()
                            .text_color(g.text_muted);
                        });
                    recessed_well(ui, g, |ui| {
                        speed_sparkline(ui, &snap.speed_history, 36.0);
                    });
                });
        }

        // Liquid Glass Batch Action Toolbar (Spec §5.4).
        ui.row()
            .w_fill()
            .px(12)
            .py(7)
            .gap_x(6)
            .gap_y(6)
            .flex_wrap()
            .items_center()
            .bg(g.toolbar_bg)
            .border(1, g.glass_border)
            .rounded(10)
            .children(|ui| {
                // Left: tri-state select all / deselect (Error tab restricts to safe/recommended).
                let is_high_risk_tab = filter == TaskFilter::Error;
                if !is_high_risk_tab {
                    let (_, all_resp) = ui
                        .row()
                        .gap(6)
                        .items_center()
                        .layout_priority(1.0)
                        .children_with_response(|ui| {
                            let _ = tri_checkbox(ui, all_tri, g);
                            let label = if visible_selected_count > 0 {
                                format!(
                                    "{} ({}/{})",
                                    if visible_selected_count == filtered_len {
                                        s.pick("取消全选", "Deselect")
                                    } else {
                                        s.pick("全选", "All")
                                    },
                                    visible_selected_count,
                                    filtered_len
                                )
                            } else {
                                format!("{} ({})", s.pick("全选", "All"), filtered_len)
                            };
                            ui.text(label)
                                .text_size(12)
                                .font_medium()
                                .text_color(g.text)
                                .truncate();
                        });
                    if all_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if all_resp.clicked() && filtered_len > 0 {
                        if visible_selected_count == filtered_len {
                            for &i in &cache.indices {
                                selected_ids.remove(&snap.tasks[i].id);
                            }
                        } else {
                            for &i in &cache.indices {
                                selected_ids.insert(snap.tasks[i].id.clone());
                            }
                        }
                    }
                } else {
                    ui.text(format!(
                        "{} ({}/{})",
                        s.pick("已选", "Selected"),
                        visible_selected_count,
                        filtered_len
                    ))
                    .text_size(12)
                    .font_medium()
                    .text_color(g.text_muted);
                }

                // Smart safe selection: selects completed / paused / error items without touching active transfers.
                if pill_button(
                    ui,
                    s.pick("仅选推荐", "Safe only"),
                    None,
                    PillStyle::Subtle,
                    filtered_len == 0,
                    g,
                ) {
                    for &i in &cache.indices {
                        let t = &snap.tasks[i];
                        if !t.status.is_running() {
                            selected_ids.insert(t.id.clone());
                        } else {
                            selected_ids.remove(&t.id);
                        }
                    }
                }

                if pill_button(
                    ui,
                    s.pick("反选", "Invert"),
                    None,
                    PillStyle::Subtle,
                    filtered_len == 0,
                    g,
                ) {
                    for &i in &cache.indices {
                        let id = &snap.tasks[i].id;
                        if !selected_ids.remove(id) {
                            selected_ids.insert(id.clone());
                        }
                    }
                }

                if visible_selected_count > 0
                    && pill_button(
                        ui,
                        s.pick("清空本页", "Clear"),
                        None,
                        PillStyle::Subtle,
                        false,
                        g,
                    )
                {
                    for &i in &cache.indices {
                        selected_ids.remove(&snap.tasks[i].id);
                    }
                }

                ui.spacer();

                // Right: compact floating-white sort capsule + 14px divider + expand/collapse all.
                glass_segmented(
                    ui,
                    sort,
                    &[
                        (TaskSort::Newest, s.pick("最新", "Recent")),
                        (TaskSort::SizeDesc, s.pick("按大小", "Size")),
                        (TaskSort::NameAsc, s.pick("按名称", "Name")),
                    ],
                    g,
                );

                glass_v_divider(ui, 14.0, g);

                if pill_button(
                    ui,
                    if any_expanded {
                        s.pick("全部收起", "Collapse")
                    } else {
                        s.pick("全部展开", "Expand")
                    },
                    Some(if any_expanded {
                        IconName::CollapseAll
                    } else {
                        IconName::ChevronDown
                    }),
                    PillStyle::Subtle,
                    filtered_len == 0,
                    g,
                ) {
                    if any_expanded {
                        for &i in &cache.indices {
                            expanded_rows.remove(&snap.tasks[i].id);
                        }
                    } else {
                        for &i in &cache.indices {
                            expanded_rows.insert(snap.tasks[i].id.clone());
                        }
                    }
                }
            });

        // Drag-and-drop torrent hint.
        if ui.files_hovering() {
            ui.row()
                .w_fill()
                .p(12)
                .justify_center()
                .items_center()
                .gap(8)
                .bg(g.primary.alpha(0.12))
                .border(1, g.primary)
                .border_dashed()
                .rounded(12)
                .children(|ui| {
                    ui.icon(IconName::Download).text_color(g.primary);
                    ui.text(s.pick(
                        "松开以添加 .torrent 种子文件",
                        "Drop .torrent file to add task",
                    ))
                    .text_size(13)
                    .font_semibold()
                    .text_color(g.primary);
                });
        }

        // Scrollable task list (flex-1 min-h-0).
        if filtered_len == 0 {
            ui.column()
                .fill()
                .center()
                .gap(12)
                .p(32)
                .children(|ui| {
                    squircle_icon(ui, g.primary, IconName::DownloadLine, 48.0, 24.0);
                    if snap.tasks.is_empty() {
                        ui.text(s.pick("暂无下载任务", "No Download Tasks"))
                            .text_size(17)
                            .font_semibold()
                            .text_color(g.text);
                        ui.text(s.pick(
                            "支持多线程 HTTP/HTTPS 分片、磁力链接与 BitTorrent 种子（纯 Rust 引擎）",
                            "Multi-segment HTTP/HTTPS, Magnet & BitTorrent powered by native Rust",
                        ))
                        .text_size(12.5)
                        .text_color(g.text_muted);
                        if pill_button(
                            ui,
                            s.pick("新建下载任务", "New Download"),
                            Some(IconName::Plus),
                            PillStyle::Primary,
                            false,
                            g,
                        ) {
                            actions.open_add_task = true;
                        }
                    } else {
                        ui.text(s.pick("当前筛选条件下没有匹配的任务", "No matching tasks"))
                            .text_size(14)
                            .text_color(g.text_muted);
                        if !search.trim().is_empty()
                            && pill_button(
                                ui,
                                s.pick("清空搜索词", "Clear search"),
                                None,
                                PillStyle::Glass,
                                false,
                                g,
                            )
                        {
                            search.clear();
                        }
                    }
                });
        } else {
            ui.scroll()
                .fill()
                .scrollbar(Scrollbar::Hover)
                .gap(8)
                .pr(4)
                .children(|ui| {
                    for &idx in &cache.indices {
                        let task = &snap.tasks[idx];
                        let is_checked = selected_ids.contains(&task.id);
                        let is_expanded = expanded_rows.contains(&task.id);
                        ui.key(&task.id, |ui| {
                            render_task_row(
                                ui,
                                task,
                                core,
                                unit,
                                is_checked,
                                is_expanded,
                                selected_ids,
                                expanded_rows,
                                bt_file_drafts,
                                g,
                                s,
                                &mut actions,
                            );
                        });
                    }
                });
        }
    });

    actions
}

#[allow(clippy::too_many_arguments)]
fn render_task_row(
    ui: &mut Ui<'_>,
    task: &DownloadTask,
    core: &CoreHandle,
    unit: ByteUnitSystem,
    is_checked: bool,
    is_expanded: bool,
    selected_ids: &mut HashSet<String>,
    expanded_rows: &mut HashSet<String>,
    bt_file_drafts: &mut HashMap<String, HashSet<usize>>,
    g: &GlassTokens,
    s: Strings,
    actions: &mut DownloadsActions,
) {
    let border_col = if is_checked {
        g.primary.alpha(0.48)
    } else if is_expanded {
        g.primary.alpha(if g.dark { 0.42 } else { 0.34 })
    } else {
        g.card_border
    };
    let bg_col = if is_checked {
        g.primary.alpha(if g.dark { 0.09 } else { 0.05 })
    } else {
        g.card_bg
    };

    let (badge_icon, badge_color) = task_visual_badge(&task.name, task.task_type.is_bt());
    let (status_bg, status_fg) = g.status_badge_colors(task.status);
    let short_path = shorten_home_path(&task.final_path);

    ui.column()
        .w_fill()
        .bg(bg_col)
        .border(1, border_col)
        .rounded(12)
        .hover(|st| {
            st.border(
                1,
                if is_expanded || is_checked {
                    g.primary.alpha(0.55)
                } else {
                    g.primary.alpha(0.35)
                },
            )
        })
        .children(|ui| {
            // Primary row (Spec §5.4). Clicking anywhere on the row header toggles inline details.
            let mut child_action_clicked = false;
            let (_, header_resp) = ui
                .row()
                .w_fill()
                .px(12)
                .py(10)
                .gap(10)
                .items_center()
                .children_with_response(|ui| {
                    // 1. Expand/collapse chevron.
                    let chev = if is_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    if mini_icon_btn(ui, chev, Some(g.text_muted), g) {
                        child_action_clicked = true;
                        if is_expanded {
                            expanded_rows.remove(&task.id);
                        } else {
                            expanded_rows.insert(task.id.clone());
                        }
                    }

                    // 2. Three-state checkbox.
                    let cb_state = if is_checked {
                        TriState::Checked
                    } else {
                        TriState::Unchecked
                    };
                    if tri_checkbox(ui, cb_state, g) {
                        child_action_clicked = true;
                        if is_checked {
                            selected_ids.remove(&task.id);
                        } else {
                            selected_ids.insert(task.id.clone());
                        }
                    }

                    // 3. 28×28 colored squircle icon badge.
                    squircle_icon(ui, badge_color, badge_icon, 28.0, 15.0);

                    // 4. Center title, badges, path subtitle, and progress bar.
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            ui.row().w_fill().children(|ui| {
                                ui.text(&task.name)
                                    .text_size(13.5)
                                    .font_medium()
                                    .text_color(g.text)
                                    .truncate();
                            });

                            let proto = match task.task_type {
                                TaskType::Http => "HTTP",
                                TaskType::Bt => "BT",
                                TaskType::Magnet => "MAGNET",
                            };
                            tag_pill(ui, proto, g);
                            glass_badge(ui, s.status_label(task.status), status_bg, status_fg);
                        });

                        ui.row().w_fill().items_center().gap(8).children(|ui| {
                            ui.text(&short_path)
                                .text_size(11.5)
                                .text_color(g.text_muted)
                                .truncate();

                            if task.status == TaskStatus::Error
                                && let Some(err) = &task.error_message
                            {
                                ui.text(format!("· {err}"))
                                    .text_size(11.5)
                                    .text_color(g.danger)
                                    .truncate();
                            }
                        });

                        progress_bar(ui, task.progress, status_bar_color(task.status, g.dark), 3.5);
                    });

                    // 5. Inline contextual actions (play/pause/retry, open, reveal in Finder, remove).
                    ui.row().items_center().gap(2).children(|ui| {
                        if task.status == TaskStatus::Seeding {
                            if mini_icon_btn(ui, IconName::Stop, Some(g.warning_text), g) {
                                child_action_clicked = true;
                                core.send(CoreCommand::StopSeeding(task.id.clone()));
                            }
                        } else if task.status.is_pausable() {
                            if mini_icon_btn(ui, IconName::Pause, Some(g.text), g) {
                                child_action_clicked = true;
                                core.send(CoreCommand::PauseTask(task.id.clone()));
                            }
                        } else if task.status == TaskStatus::Paused {
                            if mini_icon_btn(ui, IconName::Play, Some(g.primary), g) {
                                child_action_clicked = true;
                                core.send(CoreCommand::ResumeTask(task.id.clone()));
                            }
                        } else if task.status == TaskStatus::Error
                            && mini_icon_btn(ui, IconName::Refresh, Some(g.primary), g)
                        {
                            child_action_clicked = true;
                            core.send(CoreCommand::RetryTask(task.id.clone()));
                        }

                        if task.status == TaskStatus::Completed
                            && mini_icon_btn(ui, IconName::FileOpen, Some(g.text_muted), g)
                        {
                            child_action_clicked = true;
                            open_task_file(&task.final_path);
                        }

                        if mini_icon_btn(ui, IconName::FolderOpen, Some(g.text_muted), g) {
                            child_action_clicked = true;
                            reveal_in_file_manager(&task.final_path);
                        }

                        if mini_icon_btn(ui, IconName::Trash, Some(g.danger), g) {
                            child_action_clicked = true;
                            actions.request_delete = Some(DeleteConfirmState {
                                task_ids: vec![task.id.clone()],
                                summary_label: task.name.clone(),
                                delete_files: false,
                            });
                        }
                    });

                    // 6. Right-aligned bold technical-mono primary metric + muted secondary metric (Spec §4).
                    ui.column()
                        .min_w(98)
                        .layout_priority(1.0)
                        .items_end()
                        .gap(2)
                        .tabular_nums(true)
                        .children(|ui| {
                            let primary_metric = if task.total_bytes > 0 {
                                format_bytes(task.total_bytes, unit)
                            } else if task.downloaded_bytes > 0 {
                                format_bytes(task.downloaded_bytes, unit)
                            } else {
                                "--".to_string()
                            };
                            ui.text(primary_metric)
                                .text_size(12.5)
                                .mono()
                                .font_semibold()
                                .text_color(g.text)
                                .truncate();

                            if task.download_speed > 0 {
                                let eta = if task.eta_seconds > 0 {
                                    format!(" · {}", format_eta(task.eta_seconds))
                                } else {
                                    String::new()
                                };
                                ui.text(format!(
                                    "↓ {}{}",
                                    format_speed(task.download_speed, unit),
                                    eta
                                ))
                                .text_size(11)
                                .mono()
                                .text_color(download_color(g.dark));
                            } else if task.upload_speed > 0 {
                                ui.text(format!("↑ {}", format_speed(task.upload_speed, unit)))
                                    .text_size(11)
                                    .mono()
                                    .text_color(upload_color(g.dark));
                            } else if task.total_bytes > 0 {
                                ui.text(format!(
                                    "{} ({:.0}%)",
                                    format_bytes(task.downloaded_bytes, unit),
                                    task.progress * 100.0
                                ))
                                .text_size(11)
                                .mono()
                                .text_color(g.text_muted);
                            } else {
                                ui.text(s.status_label(task.status))
                                    .text_size(11)
                                    .text_color(g.text_muted);
                            }
                        });
                });

            if header_resp.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if header_resp.clicked() && !child_action_clicked {
                if is_expanded {
                    expanded_rows.remove(&task.id);
                } else {
                    expanded_rows.insert(task.id.clone());
                }
            }

            // Expandable inline details inside a Recessed Inner Well (replaces standalone Inspector).
            if is_expanded {
                inset_divider(ui, g);
                ui.column()
                    .w_fill()
                    .pl(52)
                    .pr(14)
                    .py(10)
                    .children(|ui| {
                        recessed_well(ui, g, |ui| {
                            render_inline_details(ui, task, core, unit, bt_file_drafts, g, s);
                        });
                    });
            }
        });
}

fn render_inline_details(
    ui: &mut Ui<'_>,
    task: &DownloadTask,
    core: &CoreHandle,
    unit: ByteUnitSystem,
    bt_file_drafts: &mut HashMap<String, HashSet<usize>>,
    g: &GlassTokens,
    s: Strings,
) {
    // 1. Error callout when task failed.
    if let Some(err) = &task.error_message {
        ui.column()
            .w_fill()
            .p(9)
            .gap(4)
            .bg(g.danger.alpha(0.12))
            .border(1, g.danger.alpha(0.35))
            .rounded(9)
            .children(|ui| {
                ui.text(s.pick("错误详情", "Error Details"))
                    .text_size(11.5)
                    .font_semibold()
                    .text_color(g.danger);
                ui.text(err)
                    .text_size(11.5)
                    .text_color(g.text)
                    .selectable();
            });
    }

    // 2. Progress / speed / ETA telemetry bar.
    ui.row()
        .w_fill()
        .items_center()
        .gap(12)
        .tabular_nums(true)
        .children(|ui| {
            ui.text(format!(
                "{}: {} / {} ({:.1}%)",
                s.pick("进度", "Progress"),
                format_bytes(task.downloaded_bytes, unit),
                format_bytes(task.total_bytes, unit),
                task.progress * 100.0
            ))
            .text_size(11.5)
            .mono()
            .font_medium()
            .text_color(g.text);

            ui.spacer();

            ui.text(format!("↓ {}", format_speed(task.download_speed, unit)))
                .text_size(11.5)
                .mono()
                .font_semibold()
                .text_color(download_color(g.dark));
            ui.text(format!("↑ {}", format_speed(task.upload_speed, unit)))
                .text_size(11.5)
                .mono()
                .font_semibold()
                .text_color(upload_color(g.dark));
            ui.text(format!("ETA {}", format_eta(task.eta_seconds)))
                .text_size(11)
                .mono()
                .text_color(g.text_muted);
        });

    // 3. Contextual quick action pills.
    ui.flow().w_fill().gap(6).children(|ui| {
        if task.status == TaskStatus::Seeding {
            if pill_button(
                ui,
                s.pick("停止做种", "Stop seeding"),
                Some(IconName::Stop),
                PillStyle::Glass,
                false,
                g,
            ) {
                core.send(CoreCommand::StopSeeding(task.id.clone()));
            }
        } else if task.status.is_pausable() {
            if pill_button(
                ui,
                s.pick("暂停", "Pause"),
                Some(IconName::Pause),
                PillStyle::Glass,
                false,
                g,
            ) {
                core.send(CoreCommand::PauseTask(task.id.clone()));
            }
        } else if task.status == TaskStatus::Paused {
            if pill_button(
                ui,
                s.pick("继续下载", "Resume"),
                Some(IconName::Play),
                PillStyle::Primary,
                false,
                g,
            ) {
                core.send(CoreCommand::ResumeTask(task.id.clone()));
            }
        } else if task.status == TaskStatus::Error
            && pill_button(
                ui,
                s.pick("立即重试", "Retry"),
                Some(IconName::Refresh),
                PillStyle::Primary,
                false,
                g,
            )
        {
            core.send(CoreCommand::RetryTask(task.id.clone()));
        }

        if task.status == TaskStatus::Completed
            && pill_button(
                ui,
                s.pick("打开文件", "Open"),
                Some(IconName::FileOpen),
                PillStyle::Glass,
                false,
                g,
            )
        {
            open_task_file(&task.final_path);
        }

        if pill_button(
            ui,
            s.pick("在访达中定位", "Reveal"),
            Some(IconName::FolderOpen),
            PillStyle::Glass,
            false,
            g,
        ) {
            reveal_in_file_manager(&task.final_path);
        }

        if let Some(uri) = task.uris.first()
            && pill_button(
                ui,
                s.pick("复制链接", "Copy URL"),
                Some(IconName::Copy),
                PillStyle::Glass,
                false,
                g,
            )
        {
            ui.copy_text(uri);
            ui.toast(s.pick("已复制下载链接", "URL copied")).success();
        }
    });

    glass_h_divider(ui, g);

    // 4. Structured metadata key-value rows (all values selectable).
    ui.column().w_fill().gap(6).children(|ui| {
        inline_kv(
            ui,
            s.pick("保存路径", "Save Path"),
            shorten_home_path(&task.final_path),
            true,
            g,
        );

        if let Some(uri) = task.uris.first() {
            inline_kv(ui, s.pick("来源链接", "Source URL"), uri, true, g);
        }

        if let Some(bt) = &task.bt {
            inline_kv(ui, "InfoHash", &bt.info_hash, true, g);
            inline_kv(
                ui,
                s.pick("节点 / 分享率", "Peers / Ratio"),
                format!(
                    "{} peers · {} seeds · ratio {:.2} · {} trackers",
                    bt.peers,
                    bt.seeds,
                    bt.ratio,
                    bt.trackers.len()
                ),
                true,
                g,
            );
        } else {
            inline_kv(
                ui,
                s.pick("分片并发", "Split Connections"),
                format!(
                    "{} {} / {} {}",
                    task.connections,
                    s.pick("活跃连接", "active"),
                    task.split,
                    s.pick("分片", "splits")
                ),
                false,
                g,
            );
        }
    });

    // 5. Files list (with interactive BT multi-file selection + apply).
    if !task.files.is_empty() {
        glass_h_divider(ui, g);

        let is_bt_multi = task.task_type.is_bt() && task.files.len() > 1;
        if is_bt_multi {
            bt_file_drafts.entry(task.id.clone()).or_insert_with(|| {
                task.files
                    .iter()
                    .filter(|f| f.selected)
                    .map(|f| f.index)
                    .collect()
            });
        }

        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(format!(
                "{} ({})",
                s.pick("文件列表", "Files"),
                task.files.len()
            ))
            .text_size(11.5)
            .font_semibold()
            .text_color(g.text_muted);

            ui.spacer();

            if is_bt_multi
                && let Some(selected_set) = bt_file_drafts.get(&task.id)
            {
                let selected_count = selected_set.len();
                let is_empty = selected_set.is_empty();
                ui.text(format!(
                    "{} {}/{}",
                    s.pick("已勾选", "Selected"),
                    selected_count,
                    task.files.len()
                ))
                .text_size(11)
                .mono()
                .tabular_nums(true)
                .text_color(g.text_muted);

                if pill_button(
                    ui,
                    s.pick("应用勾选", "Apply"),
                    Some(IconName::Check),
                    PillStyle::Primary,
                    is_empty,
                    g,
                ) {
                    let mut list: Vec<usize> = selected_set.iter().copied().collect();
                    list.sort_unstable();
                    core.send(CoreCommand::UpdateBtSelectedFiles {
                        id: task.id.clone(),
                        selected_files: list,
                    });
                    ui.toast(s.pick("已更新 BT 文件选择", "Updated selected files"))
                        .success();
                }
            }
        });

        let render_files = |ui: &mut Ui<'_>, drafts: &mut HashMap<String, HashSet<usize>>| {
            for file in &task.files {
                let pct = if file.size > 0 {
                    (file.completed_bytes as f64 / file.size as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.key(file.index, |ui| {
                    ui.column()
                        .w_fill()
                        .px(8)
                        .py(6)
                        .gap(4)
                        .bg(g.well_tile_bg)
                        .border(1, g.well_tile_border)
                        .rounded(8)
                        .children(|ui| {
                            ui.row()
                                .w_fill()
                                .items_center()
                                .gap(6)
                                .tabular_nums(true)
                                .children(|ui| {
                                    if is_bt_multi
                                        && let Some(set) = drafts.get_mut(&task.id)
                                    {
                                        let mut checked = set.contains(&file.index);
                                        if ui.checkbox(&mut checked, &file.path).changed() {
                                            if checked {
                                                set.insert(file.index);
                                            } else {
                                                set.remove(&file.index);
                                            }
                                        }
                                    } else {
                                        ui.icon(IconName::FileText)
                                            .size(12)
                                            .text_color(g.text_muted);
                                        ui.text(&file.path)
                                            .text_size(11.5)
                                            .text_color(g.text)
                                            .truncate();
                                    }
                                    ui.spacer();
                                    ui.text(format!(
                                        "{} ({:.0}%)",
                                        format_bytes(file.size, unit),
                                        pct * 100.0
                                    ))
                                    .text_size(11)
                                    .mono()
                                    .text_color(g.text_muted);
                                });
                            progress_bar(ui, pct, download_color(g.dark), 3.0);
                        });
                });
            }
        };

        if task.files.len() > 5 {
            ui.scroll()
                .w_fill()
                .max_h(180)
                .scrollbar(Scrollbar::Hover)
                .gap(5)
                .pr(4)
                .children(|ui| render_files(ui, bt_file_drafts));
        } else {
            ui.column()
                .w_fill()
                .gap(5)
                .children(|ui| render_files(ui, bt_file_drafts));
        }
    }
}

fn inline_kv(
    ui: &mut Ui<'_>,
    label: &str,
    value: impl std::fmt::Display,
    mono: bool,
    g: &GlassTokens,
) {
    ui.row().w_fill().items_start().gap(10).children(|ui| {
        ui.row().w(82).layout_priority(1.0).children(|ui| {
            ui.text(label)
                .text_size(11)
                .font_medium()
                .text_color(g.text_muted)
                .truncate();
        });
        ui.column().w_fill().children(|ui| {
            let t = ui
                .text(value)
                .text_size(11.5)
                .text_color(g.text)
                .selectable();
            if mono {
                t.mono();
            }
        });
    });
}
