use super::{App, BLUE, MUTED};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const DAYS: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
const PERIODS: usize = 7;
const LABEL: u16 = 14;

// Colors follow the school legend. Symbols are used when the terminal colors are disabled.
const STATES: [(Color, &str, &str); 7] = [
    (Color::Reset, ".", "空闲"),
    (Color::Rgb(228, 104, 104), "P", "排课"),
    (Color::Rgb(158, 104, 104), "T", "调课"),
    (Color::Rgb(57, 78, 214), "K", "考试"),
    (Color::Rgb(119, 191, 109), "L", "实验"),
    (Color::Rgb(216, 204, 86), "O", "其他"),
    (Color::Reset, "?", "未知"),
];

fn occupancy(state: u8, width: u16, colored: bool) -> Span<'static> {
    let (color, symbol, _) = STATES[usize::from(state).min(STATES.len() - 1)];
    if colored && color != Color::Reset {
        Span::styled(" ".repeat(usize::from(width)), Style::default().bg(color))
    } else {
        Span::styled(
            center(symbol, width),
            if colored {
                Style::default().fg(MUTED)
            } else {
                Style::default()
            },
        )
    }
}

fn center(text: &str, width: u16) -> String {
    let width = usize::from(width);
    let used = text.width();
    let padding = width.saturating_sub(used);
    let left = padding / 2;
    format!("{}{text}{}", " ".repeat(left), " ".repeat(padding - left))
}

fn room_label(name: &str, selected: bool) -> String {
    let mut label = if selected {
        "› ".to_owned()
    } else {
        "  ".to_owned()
    };
    let mut width = 2;
    for ch in name.chars() {
        let char_width = ch.width().unwrap_or(0);
        if width + char_width > usize::from(LABEL) {
            break;
        }
        label.push(ch);
        width += char_width;
    }
    label.push_str(&" ".repeat(usize::from(LABEL) - width));
    label
}

fn legend(width: u16, colored: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut cells = Vec::new();
    let mut used = 0;
    for (index, (_, _, label)) in STATES.iter().enumerate() {
        let item_width = label.width() + 4;
        if used + item_width > usize::from(width) && !cells.is_empty() {
            lines.push(Line::from(std::mem::take(&mut cells)));
            used = 0;
        }
        cells.push(occupancy(index as u8, 1, colored));
        cells.push(Span::raw(format!(" {label}  ")));
        used += item_width;
    }
    if !cells.is_empty() {
        lines.push(Line::from(cells));
    }
    lines
}

pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    if area.height < 4 || area.width < LABEL + 8 {
        frame.render_widget(Paragraph::new("请放大终端以查看占用表。"), area);
        return;
    }
    let available = area.width - LABEL;
    let count = usize::from(available / (PERIODS as u16 + 1)).clamp(1, DAYS.len());
    let day_width = (available / count as u16 - 1).min(3 * PERIODS as u16);
    let cell_width = |period: usize| {
        day_width / PERIODS as u16 + u16::from(period < usize::from(day_width) % PERIODS)
    };
    app.first_room_day = app.first_room_day.min(DAYS.len() - count);
    let start_day = app.first_room_day;
    let end_day = start_day + count;

    let mut legend_rows = legend(area.width, app.colored);
    legend_rows.truncate(usize::from(area.height - 3));
    let [day_header, period_header, rows_area, legend_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(legend_rows.len() as u16),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(legend_rows), legend_area);

    let heading = app.style(BLUE).add_modifier(Modifier::BOLD);
    let separator = app.style(MUTED);
    let mut days = vec![Span::styled("  星期        ", heading)];
    let mut periods = vec![Span::styled("  教室 (容量) ", heading)];
    for (day, label) in DAYS.iter().enumerate().take(end_day).skip(start_day) {
        let date = app
            .room_monday
            .and_then(|monday| monday.checked_add(jiff::Span::new().days(day as i64)).ok());
        let title = match date {
            Some(date) if day_width < 10 => {
                format!("{label}{:02}/{:02}", date.month(), date.day())
            }
            Some(date) => format!("周{label} {:02}/{:02}", date.month(), date.day()),
            None => format!("周{label}"),
        };
        days.push(Span::styled("│", separator));
        days.push(Span::styled(center(&title, day_width), heading));
        periods.push(Span::styled("│", separator));
        for period in 0..PERIODS {
            periods.push(Span::styled(
                center(&(period + 1).to_string(), cell_width(period)),
                heading,
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(days)), day_header);
    frame.render_widget(Paragraph::new(Line::from(periods)), period_header);

    let selected = app.selection.selected().unwrap_or(0);
    let rows_fit = usize::from(rows_area.height);
    let mut offset = app
        .selection
        .offset()
        .min(app.visible.len().saturating_sub(rows_fit));
    if selected < offset {
        offset = selected;
    } else if selected >= offset + rows_fit {
        offset = selected + 1 - rows_fit;
    }
    *app.selection.offset_mut() = offset;
    let mut lines = Vec::new();
    for (index, row_id) in app
        .visible
        .iter()
        .copied()
        .enumerate()
        .skip(offset)
        .take(rows_fit)
    {
        let fields = &app.rows[row_id];
        let name = format!("{} ({})", fields[0], fields[1]);
        let mut row = vec![Span::styled(
            room_label(&name, index == selected),
            if index == selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            },
        )];
        for day in start_day..end_day {
            row.push(Span::styled("│", separator));
            for period in 0..PERIODS {
                let state = app.room_cells[row_id][day * PERIODS + period];
                row.push(occupancy(state, cell_width(period), app.colored));
            }
        }
        lines.push(Line::from(row));
    }
    frame.render_widget(Paragraph::new(lines), rows_area);
}

const PIANO_HOURS: usize = 14;
const PIANO_LABEL: u16 = 18;
const PIANO_STATES: [(Color, &str, &str); 5] = [
    (Color::Reset, "?", "未知"),
    (Color::Reset, ".", "空闲"),
    (Color::Rgb(216, 204, 86), "o", "申请"),
    (Color::Rgb(228, 104, 104), "#", "占用"),
    (Color::Rgb(128, 128, 128), "x", "锁定"),
];

fn piano_cell(state: u8, width: u16, colored: bool) -> Span<'static> {
    let (color, symbol, _) = PIANO_STATES[usize::from(state).min(PIANO_STATES.len() - 1)];
    if colored && color != Color::Reset {
        Span::styled(
            center(symbol, width),
            Style::default().bg(color).fg(Color::Black),
        )
    } else {
        Span::styled(
            center(symbol, width),
            if colored {
                Style::default().fg(MUTED)
            } else {
                Style::default()
            },
        )
    }
}

fn trim_label(text: &str, max_width: u16, selected: bool) -> String {
    let mut label = if selected {
        "› ".to_owned()
    } else {
        "  ".to_owned()
    };
    let mut width = 2;
    for ch in text.chars() {
        let char_width = ch.width().unwrap_or(0);
        if width + char_width > usize::from(max_width) {
            break;
        }
        label.push(ch);
        width += char_width;
    }
    label.push_str(&" ".repeat(usize::from(max_width) - width));
    label
}

pub(super) fn draw_piano(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    if area.height < 4 || area.width < PIANO_LABEL + PIANO_HOURS as u16 + 2 {
        frame.render_widget(Paragraph::new("请放大终端以查看琴房时段表。"), area);
        return;
    }
    let available = area.width - PIANO_LABEL;
    let slot_width = (available / PIANO_HOURS as u16).clamp(1, 4);
    let [header, rows_area, legend_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let heading = app.style(BLUE).add_modifier(Modifier::BOLD);
    let separator = app.style(MUTED);
    let mut hdr = vec![Span::styled(
        trim_label("房间 (*配钢琴)", PIANO_LABEL, false),
        heading,
    )];
    for h in 8..22 {
        let title = if slot_width >= 2 {
            format!("{h:02}")
        } else {
            format!("{}", h % 10)
        };
        hdr.push(Span::styled(center(&title, slot_width), heading));
    }
    frame.render_widget(Paragraph::new(Line::from(hdr)), header);

    let mut legend = Vec::new();
    for state in 1u8..=4 {
        let (_, _, label) = PIANO_STATES[usize::from(state)];
        legend.push(piano_cell(state, 1, app.colored));
        legend.push(Span::raw(format!(" {label}  ")));
    }
    legend.push(Span::styled(
        "│ * 配钢琴  预约 https://xshdzx.bjtu.edu.cn/hdzx_v4/order#/",
        separator,
    ));
    frame.render_widget(Paragraph::new(Line::from(legend)), legend_area);

    let selected = app.selection.selected().unwrap_or(0);
    let rows_fit = usize::from(rows_area.height);
    let mut offset = app
        .selection
        .offset()
        .min(app.visible.len().saturating_sub(rows_fit));
    if selected < offset {
        offset = selected;
    } else if selected >= offset + rows_fit {
        offset = selected + 1 - rows_fit;
    }
    *app.selection.offset_mut() = offset;

    let mut lines = Vec::new();
    for (index, row_id) in app
        .visible
        .iter()
        .copied()
        .enumerate()
        .skip(offset)
        .take(rows_fit)
    {
        let fields = &app.rows[row_id];
        let mut row = vec![Span::styled(
            trim_label(&fields[0], PIANO_LABEL, index == selected),
            if index == selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            },
        )];
        let hours = app
            .piano_hours
            .get(row_id)
            .copied()
            .unwrap_or([0; PIANO_HOURS]);
        for state in hours {
            row.push(piano_cell(state, slot_width, app.colored));
        }
        lines.push(Line::from(row));
    }
    frame.render_widget(Paragraph::new(lines), rows_area);
}

pub(super) fn monday(
    weeks: &[campus_core::AcademicWeek],
    term: &str,
    week: u8,
    now: i64,
) -> Option<jiff::civil::Date> {
    let active = (term == "current")
        .then(|| campus_core::calendar::current_week(weeks, now))
        .flatten();
    let term = if term == "current" {
        &active.as_ref()?.0
    } else {
        term
    };
    weeks
        .iter()
        .find(|w| w.term == term && w.week == week)?
        .monday
        .parse()
        .ok()
}
