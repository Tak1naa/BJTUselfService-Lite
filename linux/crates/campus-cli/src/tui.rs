mod rooms_grid;
mod schedule_grid;

use crate::{
    args::{Args, Color, Format},
    now, open_database, palette, runtime,
};
use campus_core::{Error, Result};
use campus_db::{Database, config::Config, paths::Paths, storage};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color as Ink, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

const fn ink(c: palette::Rgb) -> Ink {
    Ink::Rgb(c.0, c.1, c.2)
}

const BLUE: Ink = ink(palette::ACCENT);
const CYAN: Ink = ink(palette::CYAN);
const GREEN: Ink = ink(palette::GREEN);
const RED: Ink = ink(palette::RED);
const MUTED: Ink = ink(palette::MUTED);
const AMBER: Ink = ink(palette::AMBER);
const FAINT: Ink = ink(palette::FAINT);
const SELECTION: Ink = ink(palette::SELECTION);
const TEXT: Ink = ink(palette::TEXT);

fn submission_color(status: &str) -> Option<Ink> {
    match status {
        "已提交" | "按时提交" => Some(GREEN),
        "未提交" | "已逾期" => Some(RED),
        "草稿 · 待最终提交" | "逾期提交" | "待提交" => Some(AMBER),
        _ => None,
    }
}

fn homework_submission_color(status: &str, end_time: Option<&str>, current: i64) -> Option<Ink> {
    if status == "未提交"
        && end_time
            .and_then(campus_core::parse::parse_homework_due)
            .is_some_and(|due| due < current)
    {
        return Some(MUTED);
    }
    submission_color(status)
}

struct Page {
    dataset: &'static str,
    title: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

const PAGES: &[Page] = &[
    Page {
        dataset: "courses",
        title: "课表",
        fields: &[
            ("name", "课程"),
            ("weekday", "星期"),
            ("slot", "节次"),
            ("place", "地点"),
            ("weeks_raw", "周次"),
        ],
    },
    Page {
        dataset: "homework",
        title: "作业",
        fields: &[
            ("title", "标题"),
            ("course_name", "课程"),
            ("end_time", "截止"),
            ("subStatus", "提交状态"),
            ("id", "ID"),
        ],
    },
    Page {
        dataset: "grades",
        title: "成绩",
        fields: &[
            ("course_name", "课程"),
            ("score_raw", "成绩"),
            ("credits_raw", "学分"),
            ("term", "学期"),
        ],
    },
    Page {
        dataset: "exams",
        title: "考试",
        fields: &[
            ("course_name", "课程"),
            ("time_place_raw", "时间与地点"),
            ("status", "状态"),
        ],
    },
    Page {
        dataset: "rooms",
        title: "教室",
        fields: &[("room", "教室"), ("capacity", "容量")],
    },
    Page {
        dataset: "mail",
        title: "邮箱",
        fields: &[
            ("is_read", "状态"),
            ("subject", "主题"),
            ("sender", "发件人"),
            ("has_attachments", "附件"),
            ("sent_at", "时间"),
            ("id", "ID"),
        ],
    },
    Page {
        dataset: "calendar",
        title: "学年历",
        fields: &[("term", "学期"), ("week", "周次"), ("monday", "周一日期")],
    },
    Page {
        dataset: "courseware",
        title: "课件",
        fields: &[
            ("rpName", "文件"),
            ("course_name", "课程"),
            ("download", "操作"),
        ],
    },
    Page {
        dataset: "sync",
        title: "同步",
        fields: &[
            ("dataset", "数据"),
            ("status", "状态"),
            ("last_attempt_at", "最近尝试"),
            ("last_success_at", "最近成功"),
            ("reason", "原因"),
        ],
    },
    Page {
        dataset: "phyvlab",
        title: "物理在线",
        fields: &[
            ("title", "标题"),
            ("course_name", "课程"),
            ("due_text", "截止"),
            ("status_label", "状态"),
            ("id", "ID"),
        ],
    },
];

pub fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb")
}

pub fn run(
    args: &Args,
    db: &mut Database,
    paths: &Paths,
    config: &Config,
    user: Option<&str>,
) -> Result<u8> {
    if args.json || !matches!(args.format, Format::Table) {
        return Err(Error::Usage(
            "campus tui requires the default table format".into(),
        ));
    }
    if !interactive() {
        return Err(Error::Usage(
            "campus tui requires an interactive terminal".into(),
        ));
    }

    let mut active_user = user.map(str::to_owned);
    if active_user.is_none()
        && !args.offline
        && let Ok(Some(logged_in)) = crate::interactive_login_wizard(args, db, paths, config)
    {
        active_user = Some(logged_in);
    }
    let mut account = active_user.as_deref().map(|s| db.account(s)).transpose()?;
    let update_notice = if !args.offline && config.get("update.check").as_deref() != Some("off") {
        crate::update::cached_newer_tag(db)
    } else {
        None
    };
    let update_rx = if !args.offline
        && config.get("update.check").as_deref() != Some("off")
        && update_notice.is_none()
        && crate::update::should_background_check(db, now())
    {
        let (tx, rx) = mpsc::channel();
        let bg_paths = paths.clone();
        let bg_config = Config {
            values: config.values.clone(),
        };
        std::thread::spawn(move || {
            let _ = tx.send(crate::update::background_check(&bg_paths, &bg_config));
        });
        Some(rx)
    } else {
        None
    };
    let mut app = App {
        page: 0,
        loaded_page: usize::MAX,
        rows: Vec::new(),
        row_keys: Vec::new(),
        visible: Vec::new(),
        selection: TableState::default(),
        filter: String::new(),
        editing: false,
        detail: None,
        detail_max_scroll: 0,
        info: String::new(),
        status: String::new(),
        room_key: None,
        room_cells: Vec::new(),
        room_monday: None,
        first_room_day: 0,
        piano_mode: false,
        piano_date: jiff::Timestamp::now()
            .to_zoned(campus_core::calendar::school_zone())
            .date(),
        piano_all: false,
        piano_hours: Vec::new(),
        schedule: schedule_grid::Schedule::default(),
        download_ids: Vec::new(),
        homework_overdue: Vec::new(),
        grades: Vec::new(),
        grade_summary: String::new(),
        worker: None,
        update_notice,
        update_rx,
        colored: !matches!(args.color, Color::Never) && std::env::var_os("NO_COLOR").is_none(),
        legacy_homework: config.get("homework.legacy_http").as_deref() != Some("off"),
        legacy_courseware: config.get("courseware.legacy_http").as_deref() != Some("off"),
    };
    app.load(db, account)?;
    if !args.offline
        && let Some(id) = account
        && crate::needs_initial_sync(db, id)?
    {
        app.sync_all(paths, config, active_user.as_deref());
    }
    let mut terminal = ratatui::try_init()
        .inspect_err(|_| ratatui::restore())
        .map_err(storage)?;
    let result = app.event_loop(
        &mut terminal,
        args,
        db,
        paths,
        config,
        &mut active_user,
        &mut account,
    );
    let restoration = ratatui::try_restore().map_err(storage);
    result.and(restoration).map(|()| 0)
}

enum WorkerOutcome {
    Sync(Result<Vec<Value>>),
    Download(Result<Vec<Value>>),
    DetailRefresh(Result<Value>),
}

struct App {
    page: usize,
    loaded_page: usize,
    rows: Vec<Vec<String>>,
    row_keys: Vec<String>,
    visible: Vec<usize>,
    selection: TableState,
    filter: String,
    editing: bool,
    detail: Option<(String, u16)>,
    detail_max_scroll: u16,
    info: String,
    status: String,
    room_key: Option<String>,
    room_cells: Vec<[u8; 49]>,
    room_monday: Option<jiff::civil::Date>,
    first_room_day: usize,
    piano_mode: bool,
    piano_date: jiff::civil::Date,
    piano_all: bool,
    piano_hours: Vec<[u8; 14]>,
    schedule: schedule_grid::Schedule,
    download_ids: Vec<Option<String>>,
    homework_overdue: Vec<bool>,
    grades: Vec<campus_core::Grade>,
    grade_summary: String,
    worker: Option<Receiver<WorkerOutcome>>,
    update_notice: Option<String>,
    update_rx: Option<Receiver<Option<String>>>,
    colored: bool,
    legacy_homework: bool,
    legacy_courseware: bool,
}

impl App {
    fn page(&self) -> &'static Page {
        &PAGES[self.page]
    }

    fn finish_load(&mut self, prev_key: Option<&str>, prev_detail_scroll: Option<u16>) {
        self.apply_filter();
        if let Some(key) = prev_key
            && let Some(pos) = self
                .visible
                .iter()
                .position(|&row_idx| self.row_keys.get(row_idx).map(String::as_str) == Some(key))
        {
            self.selection.select(Some(pos));
            if let Some(scroll) = prev_detail_scroll {
                self.open_detail();
                if let Some((_, s)) = self.detail.as_mut() {
                    *s = scroll;
                }
            }
        }
    }

    fn load(&mut self, db: &Database, account: Option<i64>) -> Result<()> {
        let same_page = self.loaded_page == self.page;
        let prev_key = same_page
            .then(|| {
                self.selection
                    .selected()
                    .and_then(|i| self.visible.get(i))
                    .and_then(|&row_idx| self.row_keys.get(row_idx))
                    .cloned()
            })
            .flatten();
        let prev_detail_scroll = if same_page {
            self.detail.as_ref().map(|(_, s)| *s)
        } else {
            None
        };
        self.loaded_page = self.page;
        let page = self.page();
        self.info.clear();
        self.detail = None;
        self.detail_max_scroll = 0;
        self.row_keys.clear();
        self.homework_overdue.clear();
        let id = if matches!(page.dataset, "calendar" | "sync")
            || (page.dataset == "rooms" && self.piano_mode)
        {
            Some(0)
        } else {
            account
        };
        let mut rows = if let Some(id) = id {
            match page.dataset {
                "sync" => db.sync_status(account.unwrap_or(0))?,
                "rooms" if self.piano_mode => {
                    let key =
                        campus_sync::cache_key("rooms_piano", &piano_options(self.piano_date));
                    self.info = match db.fetched_at(id, &key)? {
                        Some(time) => {
                            let suffix = db
                                .sync_failure(id, &key)?
                                .map_or_else(String::new, |reason| {
                                    format!("  ·  最近更新失败：{}", sync_reason(&reason))
                                });
                            format!("本地缓存  {}{}", time_label(time), suffix)
                        }
                        None => {
                            "暂无琴房缓存。按 +/- 切日期，a 切全部场地，p 返教室，r 查询。".into()
                        }
                    };
                    db.rows(id, &key)?
                }
                dataset => {
                    let key = if dataset == "rooms" {
                        if self.room_key.is_none() {
                            self.room_key = Some(if let Some(key) = latest_room_key(db, id)? {
                                key
                            } else {
                                let weeks = crate::from_rows(db.rows(0, "calendar")?)?;
                                let week = campus_core::calendar::current_week(&weeks, now())
                                    .map(|(_, week)| week)
                                    .or(db
                                        .pref(&format!("courses:{id}"), "current_week")?
                                        .and_then(|s| s.parse().ok()))
                                    .filter(|week| (1..=30).contains(week))
                                    .unwrap_or(1);
                                format!("rooms:current:1:{week}")
                            });
                        }
                        self.room_key.as_deref().expect("room query initialized")
                    } else {
                        dataset
                    };
                    self.info = match db.fetched_at(id, key)? {
                        Some(time) => {
                            let suffix = db
                                .sync_failure(id, key)?
                                .map_or_else(String::new, |reason| {
                                    format!("  ·  最近更新失败：{}", sync_reason(&reason))
                                });
                            format!("本地缓存  {}{}", time_label(time), suffix)
                        }
                        None if dataset == "rooms" => {
                            "暂无教室缓存。按 p 看琴房，b 切换楼宇，+/- 改周次，r 查询。".into()
                        }
                        None => db.sync_failure(id, key)?.map_or_else(
                            || "暂无缓存。按 r 同步当前页。".into(),
                            |reason| match (dataset, reason.as_str()) {
                                ("homework" | "courseware", "smart_legacy_http") => {
                                    "服务转到旧版 HTTP，当前配置已关闭 legacy_http 兼容。".into()
                                }
                                (
                                    "phyvlab",
                                    "account_required"
                                    | "captcha_required"
                                    | "credentials_rejected",
                                ) => {
                                    "请先在终端运行 campus phyvlab login 完成独立账号或验证码认证。"
                                        .into()
                                }
                                ("phyvlab", "phyvlab_profile_incomplete") => {
                                    "请先在浏览器打开 https://phyvlab.bjtu.edu.cn/ 完善个人资料后再同步。"
                                        .into()
                                }
                                _ => format!("暂无缓存  ·  {}", sync_reason(&reason)),
                            },
                        ),
                    };
                    db.rows(id, key)?
                }
            }
        } else {
            self.info = "未检测到登录账号。按 l 登录，或运行 campus auth login。".into();
            Vec::new()
        };
        if page.dataset == "courses" {
            let mut courses = campus_core::normalize_schedule(crate::from_rows(rows)?);
            courses.sort_by_key(|course| course.location_index);
            self.schedule.weeks = crate::from_rows(db.rows(0, "calendar")?)?;
            if self.schedule.week.is_none() {
                self.schedule.week =
                    campus_core::calendar::current_week(&self.schedule.weeks, now())
                        .map(|(_, week)| week)
                        .or(if let Some(account) = account {
                            db.pref(&format!("courses:{account}"), "current_week")?
                                .and_then(|week| week.parse().ok())
                        } else {
                            None
                        })
                        .filter(|week| (1..=30).contains(week));
            }
            self.rows = courses
                .iter()
                .map(|course| {
                    let clean = crate::output::clean;
                    let day = ["—", "周一", "周二", "周三", "周四", "周五", "周六", "周日"]
                        [usize::from(course.weekday())];
                    vec![
                        clean(&course.name),
                        day.into(),
                        (course.slot() + 1).to_string(),
                        clean(schedule_grid::room_for_display(&course.place)),
                        clean(&course.weeks_raw),
                        format!(
                            "上课地点  {}\n教师  {}",
                            clean(&course.place),
                            clean(&course.teacher)
                        ),
                    ]
                })
                .collect();
            self.row_keys = courses
                .iter()
                .map(|c| format!("{}:{}:{}", c.course_code, c.location_index, c.weeks_mask))
                .collect();
            self.schedule.courses = courses;
            self.finish_load(prev_key.as_deref(), prev_detail_scroll);
            return Ok(());
        }
        if page.dataset == "rooms" && self.piano_mode {
            let mut piano_rows = crate::from_rows::<campus_core::PianoRoom>(rows)?;
            if !self.piano_all {
                piano_rows.retain(|r| r.room_type == 1);
            }
            self.room_cells.clear();
            self.room_monday = None;
            self.download_ids.clear();
            self.piano_hours = piano_rows
                .iter()
                .map(|r| {
                    let mut hours = [0u8; 14];
                    for (dst, src) in hours.iter_mut().zip(&r.hours) {
                        *dst = *src;
                    }
                    hours
                })
                .collect();
            self.rows = piano_rows
                .iter()
                .map(|r| {
                    let title = if r.has_piano {
                        format!("{} {}*", r.id, r.name)
                    } else {
                        format!("{} {}", r.id, r.name)
                    };
                    let free_hours = (0..14)
                        .filter(|&i| r.hours.get(i) == Some(&1))
                        .map(|i| format!("{:02}:00", i + 8))
                        .collect::<Vec<_>>();
                    let free_text = if free_hours.is_empty() {
                        "当日暂无空闲整点".into()
                    } else {
                        free_hours.join("，")
                    };
                    let detail = format!(
                        "日期  {}\n\n配钢琴  {}\n\n空闲整点  {}\n\n预约规则  单次最多 {} 小时，提前 {}–{} 天\n\n在线预约  https://xshdzx.bjtu.edu.cn/hdzx_v4/order#/",
                        r.date,
                        if r.has_piano { "是" } else { "否" },
                        free_text,
                        r.max_hour,
                        r.min_before,
                        r.max_before
                    );
                    self.download_ids.push(None);
                    self.row_keys.push(format!("piano:{}:{}", r.date, r.id));
                    vec![title, format!("上限{}h", r.max_hour), detail]
                })
                .collect();
            self.finish_load(prev_key.as_deref(), prev_detail_scroll);
            return Ok(());
        }
        if page.dataset == "rooms" {
            self.piano_hours.clear();
            self.room_cells = rows
                .iter()
                .map(|row| {
                    let mut cells = [255; 49];
                    if let Some(values) = row["cells"].as_array() {
                        for (cell, value) in cells.iter_mut().zip(values) {
                            *cell = value
                                .as_u64()
                                .and_then(|v| u8::try_from(v).ok())
                                .unwrap_or(255);
                        }
                    }
                    cells
                })
                .collect();
            let weeks = crate::from_rows(db.rows(0, "calendar")?)?;
            self.room_monday = self
                .room_key
                .as_deref()
                .and_then(room_query)
                .and_then(|(term, _, week)| rooms_grid::monday(&weeks, term, week, now()));
        }
        self.download_ids.clear();
        if page.dataset == "courseware" {
            self.rows.clear();
            for course in &rows {
                let course_name = value_for("course_name", course);
                let course_id = campus_core::parse::scalar(&course["id"]);
                for node in course["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|node| node["kind"] == "resource")
                {
                    let permitted = campus_core::parse::scalar(&node["stu_download"])
                        .is_none_or(|v| v.trim() == "2");
                    let id = course_id
                        .as_deref()
                        .zip(campus_core::parse::scalar(&node["rpId"]))
                        .filter(|_| permitted)
                        .map(|(course, resource)| format!("{course}:{resource}"));
                    self.rows.push(vec![
                        crate::output::cell(&node["rpName"]),
                        course_name.clone(),
                        if id.is_some() {
                            "d 下载"
                        } else {
                            "不可下载"
                        }
                        .into(),
                    ]);
                    self.download_ids.push(id.clone());
                    self.row_keys.push(id.unwrap_or_else(|| {
                        format!(
                            "{}:{}",
                            course_name,
                            campus_core::parse::scalar(&node["rpId"]).unwrap_or_default()
                        )
                    }));
                }
            }
            self.finish_load(prev_key.as_deref(), prev_detail_scroll);
            return Ok(());
        }
        if page.dataset == "phyvlab" {
            let activities: Vec<campus_core::phyvlab::PhyVlabActivity> = crate::from_rows(rows)?;
            let current = now();
            self.rows = activities
                .iter()
                .map(|act| {
                    let status = campus_core::phyvlab::activity_status_label(act, current);
                    let mut extra = Vec::new();
                    if let Some(open) = &act.open_text {
                        extra.push(format!("开放时间  {open}"));
                    }
                    if let Some(timing) = campus_core::phyvlab::submission_timing_label(act) {
                        extra.push(format!("提交时效  {timing}"));
                    }
                    if let Some(detail) = &act.detail {
                        if !detail.submission_status.is_empty() {
                            extra.push(format!("提交状态  {}", detail.submission_status));
                        }
                        if let Some(date) = &detail.submission_date_text {
                            extra.push(format!("提交时间  {date}"));
                        }
                        if let Some(grade) = &detail.grade_text {
                            extra.push(format!("成绩  {grade}"));
                        }
                        if let Some(feedback) = &detail.feedback_text {
                            extra.push(format!("教师评语  {feedback}"));
                        }
                        if !detail.submitted_files.is_empty() {
                            extra.push(format!("已交文件  {}", detail.submitted_files.join("，")));
                        }
                        if !detail.attachments.is_empty() {
                            let names = detail
                                .attachments
                                .iter()
                                .map(|a| a.file_name.as_str())
                                .collect::<Vec<_>>()
                                .join("，");
                            extra.push(format!("老师附件  {names}（按 d 下载至系统下载文件夹）"));
                        }
                        if !detail.description.is_empty() {
                            extra.push(detail.description.clone());
                        }
                    }
                    self.download_ids.push(
                        act.detail
                            .as_ref()
                            .is_some_and(|d| !d.attachments.is_empty())
                            .then(|| act.id.to_string()),
                    );
                    self.row_keys.push(act.id.to_string());
                    vec![
                        crate::output::clean(&act.title),
                        crate::output::clean(&act.course_name),
                        act.due_text
                            .as_deref()
                            .map(crate::output::clean)
                            .unwrap_or_else(|| "—".into()),
                        status.into(),
                        act.id.to_string(),
                        extra.join("\n\n"),
                    ]
                })
                .collect();
            self.finish_load(prev_key.as_deref(), prev_detail_scroll);
            return Ok(());
        }
        if page.dataset == "grades" {
            self.grades = crate::from_rows(rows.clone())?;
        }
        if page.dataset == "homework" {
            campus_core::parse::sort_homework(&mut rows);
            let current = now();
            self.homework_overdue = rows
                .iter()
                .map(|r| campus_core::parse::homework_is_overdue(r, current))
                .collect();
        }
        let mut current_week = None;
        if page.dataset == "calendar" {
            use campus_core::calendar::{current_week as week_at, term_at};
            let weeks: Vec<campus_core::AcademicWeek> = crate::from_rows(rows.clone())?;
            let today = now();
            current_week = week_at(&weeks, today);
            let term = current_week
                .as_ref()
                .map(|(term, _)| term.as_str())
                .or_else(|| term_at(&weeks, today))
                .or_else(|| {
                    weeks
                        .iter()
                        .max_by_key(|w| &w.monday)
                        .map(|w| w.term.as_str())
                });
            rows.retain(|row| {
                row["term"].as_str() == term
                    && row["week"]
                        .as_u64()
                        .is_some_and(|week| (1..=30).contains(&week))
            });
            rows.sort_by_key(|row| std::cmp::Reverse(row["week"].as_u64()));
        }
        self.rows = rows
            .iter()
            .map(|row| {
                let mut cells: Vec<_> = page
                    .fields
                    .iter()
                    .map(|(key, _)| value_for(key, row))
                    .collect();
                if page.dataset == "homework" {
                    let mut extra = Vec::new();
                    if let Some(items) = row["attachments"].as_array().filter(|a| !a.is_empty()) {
                        let names = items
                            .iter()
                            .filter_map(|a| a["file_name"].as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !names.is_empty() {
                            extra.push(format!("老师附件  {names}（按 d 下载至系统下载文件夹）"));
                        }
                    }
                    if let Some(items) = row["submitted_attachments"]
                        .as_array()
                        .filter(|a| !a.is_empty())
                    {
                        let names = items
                            .iter()
                            .filter_map(|a| a["file_name"].as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !names.is_empty() {
                            extra.push(format!("已交附件  {names}"));
                        }
                    }
                    let body = campus_core::parse::homework_text(
                        row["content"].as_str().unwrap_or_default(),
                    );
                    if !body.is_empty() {
                        extra.push(body);
                    }
                    cells.push(extra.join("\n\n"));
                    self.download_ids
                        .push(campus_core::parse::scalar(&row["id"]));
                } else if page.dataset == "mail" {
                    let mut extra = Vec::new();
                    if let Some(from) = row["from"].as_array().filter(|a| !a.is_empty()) {
                        let list = from
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !list.is_empty() {
                            extra.push(format!("发件人  {list}"));
                        }
                    }
                    if let Some(to) = row["to"].as_array().filter(|a| !a.is_empty()) {
                        let list = to
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !list.is_empty() {
                            extra.push(format!("收件人  {list}"));
                        }
                    }
                    if let Some(cc) = row["cc"].as_array().filter(|a| !a.is_empty()) {
                        let list = cc
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !list.is_empty() {
                            extra.push(format!("抄送  {list}"));
                        }
                    }
                    if let Some(items) = row["attachments"].as_array().filter(|a| !a.is_empty()) {
                        let names = items
                            .iter()
                            .filter_map(|a| a["name"].as_str())
                            .collect::<Vec<_>>()
                            .join("，");
                        if !names.is_empty() {
                            extra.push(format!("邮件附件  {names}（按 d 下载至系统下载文件夹）"));
                        }
                    }
                    let body = row["body_text"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| row["preview"].as_str())
                        .unwrap_or_default();
                    if !body.is_empty() {
                        extra.push(body.to_owned());
                    }
                    cells.push(extra.join("\n\n"));
                    let has_att = row["has_attachments"].as_bool() == Some(true)
                        || row["attachments"].as_array().is_some_and(|a| !a.is_empty());
                    self.download_ids.push(
                        has_att
                            .then(|| campus_core::parse::scalar(&row["id"]))
                            .flatten(),
                    );
                } else if page.dataset == "calendar"
                    && current_week.as_ref().is_some_and(|(term, week)| {
                        row["term"] == term.as_str() && row["week"] == *week
                    })
                {
                    cells[1].push_str(" 本周");
                }
                self.row_keys.push(campus_core::identity(page.dataset, row));
                cells
            })
            .collect();
        self.finish_load(prev_key.as_deref(), prev_detail_scroll);
        Ok(())
    }

    fn apply_filter(&mut self) {
        let query = self.filter.to_lowercase();
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let in_week = self.page().dataset != "courses"
                    || !self.schedule.calendar
                    || self.schedule.courses[idx].in_week(self.schedule.active_week());
                (in_week
                    && (query.is_empty()
                        || row.iter().any(|cell| cell.to_lowercase().contains(&query))))
                .then_some(idx)
            })
            .collect();
        self.selection =
            TableState::default().with_selected((!self.visible.is_empty()).then_some(0));
        if self.page().dataset == "grades" {
            let grades =
                campus_core::summarize_grades(self.visible.iter().map(|&i| &self.grades[i]));
            self.grade_summary = match (grades.weighted_average, grades.gpa) {
                (Some(mean), Some(gpa)) => {
                    let label = if grades.estimated_average {
                        "估算均分"
                    } else {
                        "加权均分"
                    };
                    format!("{label} {mean:.2}  GPA {gpa:.3}/4")
                }
                _ => "均分 —  GPA —".into(),
            };
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if let Some(index) = self.selection.selected() {
            if self.page().dataset == "courses" && self.schedule.calendar {
                self.schedule.follow_selection = true;
            }
            self.selection.select(Some(
                index
                    .saturating_add_signed(delta)
                    .min(self.visible.len() - 1),
            ));
        }
    }

    fn open_detail(&mut self) {
        if let Some(index) = self.selection.selected() {
            let page = self.page();
            let row = &self.rows[self.visible[index]];
            let piano_labels: &[(&str, &str)] = &[("room", "房间"), ("max_hour", "预约上限")];
            let fields = if page.dataset == "rooms" && self.piano_mode {
                piano_labels
            } else {
                page.fields
            };
            let mut detail = fields
                .iter()
                .zip(row)
                .map(|((_, title), value)| format!("{title}  {value}"))
                .collect::<Vec<_>>()
                .join("\n\n");
            if let Some(extra) = row.get(fields.len()).filter(|s| !s.is_empty()) {
                detail.push_str("\n\n");
                detail.push_str(extra);
            }
            self.detail_max_scroll = 0;
            self.detail = Some((detail, 0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn event_loop(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        args: &Args,
        db: &mut Database,
        paths: &Paths,
        config: &Config,
        user: &mut Option<String>,
        account: &mut Option<i64>,
    ) -> Result<()> {
        let mut redraw = true;
        let mut poll_ticks = 0u8;
        loop {
            if let Some(rx) = &self.worker {
                match rx.try_recv() {
                    Ok(outcome) => {
                        self.worker = None;
                        match outcome {
                            WorkerOutcome::Sync(result) => {
                                self.status = summarize(result);
                                self.load(db, *account)?;
                            }
                            WorkerOutcome::Download(result) => {
                                self.status = summarize_download(result);
                            }
                            WorkerOutcome::DetailRefresh(result) => match result {
                                Ok(_) => {
                                    self.load(db, *account)?;
                                    self.status = "作业详情已刷新。".into();
                                }
                                Err(err) => {
                                    self.status = format!(
                                        "作业已提交，但详情刷新失败：{}",
                                        crate::output::friendly_error(&err)
                                    );
                                }
                            },
                        }
                        redraw = true;
                    }
                    Err(TryRecvError::Disconnected) => {
                        self.worker = None;
                        self.status = "后台任务中断。".into();
                        redraw = true;
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            if let Some(rx) = &self.update_rx {
                match rx.try_recv() {
                    Ok(tag) => {
                        self.update_rx = None;
                        if let Some(tag) = tag {
                            self.update_notice = Some(tag);
                            redraw = true;
                        }
                    }
                    Err(TryRecvError::Disconnected) => {
                        self.update_rx = None;
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
            if redraw {
                terminal
                    .draw(|frame| self.draw(frame, args.offline))
                    .map_err(storage)?;
                redraw = false;
            }
            let is_idle = self.worker.is_none()
                && self.update_rx.is_none()
                && (args.offline || account.is_some());
            if !is_idle && !event::poll(Duration::from_millis(120)).map_err(storage)? {
                if !args.offline && account.is_none() {
                    poll_ticks = poll_ticks.wrapping_add(1);
                    if poll_ticks.is_multiple_of(8)
                        && let Some(new_user) = db.pref("", "default_account")?
                        && let Ok(new_id) = db.account(&new_user)
                        && db.session(new_id, "school")?.is_some()
                    {
                        *user = Some(new_user);
                        *account = Some(new_id);
                        self.load(db, *account)?;
                        self.sync_all(paths, config, user.as_deref());
                        redraw = true;
                    }
                }
                continue;
            }
            let event = event::read().map_err(storage)?;
            let Event::Key(key) = event else {
                if matches!(event, Event::Resize(_, _)) {
                    redraw = true;
                }
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            redraw = true;
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                return Ok(());
            }
            if self.editing {
                match key.code {
                    KeyCode::Esc => {
                        self.editing = false;
                        self.filter.clear();
                    }
                    KeyCode::Enter => self.editing = false,
                    KeyCode::Backspace => {
                        self.filter.pop();
                    }
                    KeyCode::Char(c) if !c.is_control() => self.filter.push(c),
                    _ => {}
                }
                self.apply_filter();
                continue;
            }
            if self.detail.is_some() {
                let max_scroll = self.detail_max_scroll;
                match key.code {
                    KeyCode::Esc | KeyCode::Enter => self.detail = None,
                    KeyCode::Down | KeyCode::Char('j') => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = scroll.saturating_add(1).min(max_scroll);
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = scroll.saturating_sub(1);
                        }
                    }
                    KeyCode::PageDown => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = scroll.saturating_add(10).min(max_scroll);
                        }
                    }
                    KeyCode::PageUp => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = scroll.saturating_sub(10);
                        }
                    }
                    KeyCode::Home => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = 0;
                        }
                    }
                    KeyCode::End => {
                        if let Some((_, scroll)) = self.detail.as_mut() {
                            *scroll = max_scroll;
                        }
                    }
                    KeyCode::Char('d')
                        if matches!(
                            self.page().dataset,
                            "homework" | "courseware" | "phyvlab" | "mail"
                        ) =>
                    {
                        self.download(args, paths, config, user.as_deref());
                    }
                    KeyCode::Char('q') => return Ok(()),
                    _ => {}
                }
                continue;
            }
            let target = match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Esc => {
                    if !self.filter.is_empty() {
                        self.filter.clear();
                        self.apply_filter();
                    } else if self.page().dataset == "rooms" && self.piano_mode {
                        self.piano_mode = false;
                        self.load(db, *account)?;
                    } else if self.page().dataset == "courses" && self.schedule.calendar {
                        self.schedule.calendar = false;
                        self.apply_filter();
                    }
                    None
                }
                KeyCode::Tab | KeyCode::Right => Some((self.page + 1) % PAGES.len()),
                KeyCode::BackTab | KeyCode::Left => {
                    Some((self.page + PAGES.len() - 1) % PAGES.len())
                }
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = (c as u8 - b'1') as usize;
                    (idx < PAGES.len()).then_some(idx)
                }
                KeyCode::Char('0') if PAGES.len() >= 10 => Some(9),
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_selection(-1);
                    None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_selection(1);
                    None
                }
                KeyCode::PageUp => {
                    self.move_selection(-12);
                    None
                }
                KeyCode::PageDown => {
                    self.move_selection(12);
                    None
                }
                KeyCode::Home => {
                    self.move_selection(isize::MIN);
                    None
                }
                KeyCode::End => {
                    self.move_selection(isize::MAX);
                    None
                }
                KeyCode::Enter => {
                    self.open_detail();
                    None
                }
                KeyCode::Char('/') => {
                    self.editing = true;
                    None
                }
                KeyCode::Char('d')
                    if matches!(
                        self.page().dataset,
                        "homework" | "courseware" | "phyvlab" | "mail"
                    ) =>
                {
                    self.download(args, paths, config, user.as_deref());
                    None
                }
                KeyCode::Char('u')
                    if self.page().dataset == "homework"
                        && !args.offline
                        && self.worker.is_none() =>
                {
                    self.upload_homework(terminal, db, paths, config, user.as_deref(), *account)?;
                    None
                }
                KeyCode::Char('l') if !args.offline && self.worker.is_none() => {
                    ratatui::restore();
                    if self.page().dataset == "phyvlab"
                        && let Some(mis_user) = user.as_deref()
                    {
                        let logged = crate::phyvlab::interactive_tui_login(
                            args, db, paths, config, mis_user,
                        );
                        *terminal = ratatui::try_init()
                            .inspect_err(|_| ratatui::restore())
                            .map_err(storage)?;
                        match logged {
                            Ok(true) => {
                                self.refresh(args, paths, config, user.as_deref());
                            }
                            Ok(false) => {
                                self.status = "已取消物理在线登录。".into();
                            }
                            Err(Error::ActionRequired("phyvlab_profile_incomplete")) => {
                                self.status = "请先在浏览器打开 https://phyvlab.bjtu.edu.cn/user/edit.php 完善个人资料。".into();
                            }
                            Err(err) => {
                                self.status = crate::output::friendly_error(&err);
                            }
                        }
                    } else {
                        let logged = crate::interactive_login_wizard(args, db, paths, config);
                        *terminal = ratatui::try_init()
                            .inspect_err(|_| ratatui::restore())
                            .map_err(storage)?;
                        match logged {
                            Ok(Some(new_user)) => {
                                *account = Some(db.account(&new_user)?);
                                *user = Some(new_user);
                                self.load(db, *account)?;
                                self.sync_all(paths, config, user.as_deref());
                            }
                            Ok(None) => {
                                self.status = "已取消登录。".into();
                            }
                            Err(err) => {
                                self.status = crate::output::friendly_error(&err);
                            }
                        }
                    }
                    None
                }
                KeyCode::Char('v') if self.page().dataset == "courses" => {
                    self.schedule.calendar = !self.schedule.calendar;
                    self.schedule.follow_selection = self.schedule.calendar;
                    self.apply_filter();
                    None
                }
                KeyCode::Char(key @ ('+' | '=' | '-'))
                    if self.page().dataset == "courses" && self.schedule.calendar =>
                {
                    self.schedule.change_week(if key == '-' { -1 } else { 1 });
                    self.apply_filter();
                    None
                }
                KeyCode::Char(key @ ('[' | ']'))
                    if self.page().dataset == "courses" && self.schedule.calendar =>
                {
                    self.schedule.first_day = if key == '[' {
                        self.schedule.first_day.saturating_sub(1)
                    } else {
                        (self.schedule.first_day + 1).min(6)
                    };
                    None
                }
                KeyCode::Char('p') if self.page().dataset == "rooms" => {
                    self.piano_mode = !self.piano_mode;
                    if self.worker.is_none() {
                        self.status.clear();
                    }
                    self.load(db, *account)?;
                    None
                }
                KeyCode::Char('a') if self.page().dataset == "rooms" && self.piano_mode => {
                    self.piano_all = !self.piano_all;
                    if self.worker.is_none() {
                        self.status.clear();
                    }
                    self.load(db, *account)?;
                    None
                }
                KeyCode::Char(key @ ('+' | '=' | '-'))
                    if self.page().dataset == "rooms" && self.piano_mode =>
                {
                    let today = jiff::Timestamp::now()
                        .to_zoned(campus_core::calendar::school_zone())
                        .date();
                    let delta = if key == '-' { -1i64 } else { 1i64 };
                    if let Ok(candidate) =
                        self.piano_date.checked_add(jiff::Span::new().days(delta))
                        && let Ok(max_date) = today.checked_add(jiff::Span::new().days(15))
                        && candidate >= today
                        && candidate <= max_date
                    {
                        self.piano_date = candidate;
                        if self.worker.is_none() {
                            self.status.clear();
                        }
                        self.load(db, *account)?;
                    }
                    None
                }
                KeyCode::Char('[') if self.page().dataset == "rooms" && !self.piano_mode => {
                    self.first_room_day = self.first_room_day.saturating_sub(1);
                    None
                }
                KeyCode::Char(']') if self.page().dataset == "rooms" && !self.piano_mode => {
                    self.first_room_day = (self.first_room_day + 1).min(6);
                    None
                }
                KeyCode::Char(key @ ('b' | 'B' | '+' | '=' | '-'))
                    if self.page().dataset == "rooms" && !self.piano_mode =>
                {
                    self.change_room(key);
                    if self.worker.is_none() {
                        self.status.clear();
                    }
                    self.load(db, *account)?;
                    None
                }
                KeyCode::Char('r') => {
                    self.refresh(args, paths, config, user.as_deref());
                    None
                }
                KeyCode::Char('U') if !args.offline && self.worker.is_none() => {
                    self.run_update(terminal, db, paths)?;
                    None
                }
                _ => None,
            };
            if let Some(page) = target {
                self.page = page;
                self.filter.clear();
                self.load(db, *account)?;
            }
        }
    }

    fn change_room(&mut self, key: char) {
        let Some((term, building, week)) = self.room_key.as_deref().and_then(room_query) else {
            return;
        };
        let buildings = crate::BUILDINGS;
        let index = buildings
            .iter()
            .position(|(id, _)| *id == building)
            .unwrap_or(0);
        let next = match key {
            'b' => (index + 1) % buildings.len(),
            'B' => (index + buildings.len() - 1) % buildings.len(),
            _ => index,
        };
        let week = match key {
            '+' | '=' => week.saturating_add(1).min(53),
            '-' => week.saturating_sub(1).max(1),
            _ => week,
        };
        let building = buildings[next].0;
        self.room_key = Some(format!("rooms:{term}:{building}:{week}"));
    }

    fn download(&mut self, args: &Args, paths: &Paths, config: &Config, user: Option<&str>) {
        if args.offline || self.worker.is_some() {
            return;
        }
        let dataset = self.page().dataset;
        let Some((user, id)) = user.zip(
            self.selection
                .selected()
                .and_then(|i| self.visible.get(i))
                .and_then(|i| self.download_ids.get(*i))
                .and_then(Option::as_deref),
        ) else {
            self.status = match dataset {
                "phyvlab" => "当前物理在线作业没有可下载的老师附件。",
                "homework" => "请选择一项作业下载附件。",
                "mail" => "当前选中邮件没有可下载附件。",
                _ => "请选择可下载的课件。",
            }
            .into();
            return;
        };
        let user = user.to_owned();
        let id = id.to_owned();
        let paths = paths.clone();
        let config = Config {
            values: config.values.clone(),
        };
        let target_dir = campus_db::paths::default_download_dir();
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        self.status = format!("正在下载至 {}…", target_dir.display());
        std::thread::spawn(move || {
            let result = (|| {
                let mut db = open_database(&paths, &config)?;
                if dataset == "phyvlab" {
                    let act_id = id
                        .parse::<i64>()
                        .map_err(|_| Error::Malformed("phyvlab activity ID"))?;
                    let files = crate::phyvlab::download_attachments(
                        &mut db,
                        &paths,
                        &config,
                        &user,
                        act_id,
                        &target_dir,
                    )?;
                    Ok(files.as_array().cloned().unwrap_or_else(|| vec![files]))
                } else if dataset == "homework" {
                    let files = crate::transfer::homework_download(
                        &db,
                        &paths,
                        &config,
                        &user,
                        &id,
                        &target_dir,
                        false,
                    )?;
                    Ok(files.as_array().cloned().unwrap_or_else(|| vec![files]))
                } else if dataset == "mail" {
                    let files = crate::transfer::mail_download(
                        &db,
                        &paths,
                        &config,
                        &user,
                        &id,
                        &target_dir,
                    )?;
                    Ok(files.as_array().cloned().unwrap_or_else(|| vec![files]))
                } else {
                    let file = crate::transfer::courseware_download(
                        &db,
                        &paths,
                        &config,
                        &user,
                        &id,
                        &target_dir,
                    )?;
                    Ok(vec![file])
                }
            })();
            let _ = tx.send(WorkerOutcome::Download(result));
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_homework(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        db: &mut Database,
        paths: &Paths,
        config: &Config,
        user: Option<&str>,
        account: Option<i64>,
    ) -> Result<()> {
        let Some((user, id, title)) = user
            .zip(
                self.selection
                    .selected()
                    .and_then(|i| self.visible.get(i).copied())
                    .and_then(|row_idx| {
                        self.download_ids
                            .get(row_idx)
                            .and_then(Option::as_deref)
                            .map(|id| {
                                let title = self
                                    .rows
                                    .get(row_idx)
                                    .and_then(|r| r.first())
                                    .map(String::as_str)
                                    .unwrap_or(id);
                                (id.to_owned(), title.to_owned())
                            })
                    }),
            )
            .map(|(u, (id, title))| (u, id, title))
        else {
            self.status = "请先登录并选中一项作业后再按 u 上传。".into();
            return Ok(());
        };

        ratatui::restore();
        let outcome = prompt_homework_upload(db, paths, config, user, &id, &title);
        *terminal = ratatui::try_init()
            .inspect_err(|_| ratatui::restore())
            .map_err(storage)?;

        match outcome {
            Ok(Some(count)) => {
                self.load(db, account)?;
                self.status = format!("已上传提交「{title}」（{count} 个文件），正在后台刷新详情…");
                let (tx, rx) = mpsc::channel();
                let bg_paths = paths.clone();
                let bg_config = Config {
                    values: config.values.clone(),
                };
                let bg_user = user.to_owned();
                let bg_id = id.clone();
                self.worker = Some(rx);
                std::thread::spawn(move || {
                    let result = (|| {
                        let mut db = open_database(&bg_paths, &bg_config)?;
                        crate::transfer::refresh_homework_detail(
                            &mut db, &bg_paths, &bg_config, &bg_user, &bg_id,
                        )
                    })();
                    let _ = tx.send(WorkerOutcome::DetailRefresh(result));
                });
            }
            Ok(None) | Err(Error::Rejected(_)) => {
                self.status = "已取消作业上传。".into();
            }
            Err(Error::SessionExpired) => {
                self.status = "会话已过期，请按 l 重新登录。".into();
            }
            Err(err) => {
                self.status = crate::output::friendly_error(&err);
            }
        }
        Ok(())
    }

    fn run_update(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        db: &Database,
        paths: &Paths,
    ) -> Result<()> {
        ratatui::restore();
        let outcome = crate::update::interactive_tui_update(db, paths);
        *terminal = ratatui::try_init()
            .inspect_err(|_| ratatui::restore())
            .map_err(storage)?;
        match outcome {
            Ok(crate::update::TuiUpdateOutcome::Cancelled) => {
                self.status = "已取消更新。".into();
            }
            Ok(crate::update::TuiUpdateOutcome::Updated(tag)) => {
                self.update_notice = None;
                self.status = format!("已原地更新至 {tag}，请重启 campus。");
            }
            Ok(crate::update::TuiUpdateOutcome::Staged(tag)) => {
                self.status = format!("已下载 {tag} 安装包至缓存目录，请按终端提示完成安装。");
            }
            Ok(crate::update::TuiUpdateOutcome::UpToDate) => {
                self.update_notice = None;
                self.status = format!("当前已是最新版本 {}。", env!("CARGO_PKG_VERSION"));
            }
            Err(err) => {
                self.status = crate::output::friendly_error(&err);
            }
        }
        Ok(())
    }

    fn sync_all(&mut self, paths: &Paths, config: &Config, user: Option<&str>) {
        if self.worker.is_some() {
            return;
        }
        let datasets: Vec<String> = crate::ALL_TUI_DATASETS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        self.spawn_sync(
            paths,
            config,
            user,
            datasets,
            BTreeMap::new(),
            "正在同步全部页面…",
        );
    }

    fn spawn_sync(
        &mut self,
        paths: &Paths,
        config: &Config,
        user: Option<&str>,
        datasets: Vec<String>,
        options: BTreeMap<String, String>,
        label: &str,
    ) {
        let (tx, rx) = mpsc::channel();
        let paths = paths.clone();
        let config = Config {
            values: config.values.clone(),
        };
        let user = user.map(str::to_owned);
        self.status = label.into();
        self.worker = Some(rx);
        std::thread::spawn(move || {
            let result = (|| {
                let mut db = open_database(&paths, &config)?;
                runtime()?.block_on(campus_sync::sync(
                    &mut db,
                    &paths,
                    &config,
                    user.as_deref(),
                    &datasets,
                    &options,
                    now(),
                ))
            })();
            let _ = tx.send(WorkerOutcome::Sync(result));
        });
    }

    fn refresh(&mut self, args: &Args, paths: &Paths, config: &Config, user: Option<&str>) {
        if args.offline || self.worker.is_some() {
            return;
        }
        let dataset = self.page().dataset;
        if user.is_none() && dataset != "calendar" && !(dataset == "rooms" && self.piano_mode) {
            self.status = "请先运行 campus auth login。".into();
            return;
        }
        if dataset == "rooms" && self.piano_mode {
            let options = piano_options(self.piano_date);
            let label = format!("正在查询 {} 琴房…", self.piano_date);
            self.spawn_sync(
                paths,
                config,
                None,
                vec!["rooms_piano".into()],
                options,
                &label,
            );
            return;
        }
        let mut options = BTreeMap::new();
        if dataset == "rooms" {
            let Some((term, rest)) = self
                .room_key
                .as_deref()
                .and_then(|s| s.strip_prefix("rooms:"))
                .and_then(|s| s.split_once(':'))
            else {
                self.status = "请先通过 campus rooms grid 设置楼宇和周次。".into();
                return;
            };
            let Some((building, week)) = rest.split_once(':') else {
                return;
            };
            options.extend([
                ("term".into(), term.into()),
                ("building".into(), building.into()),
                ("week".into(), week.into()),
            ]);
        }
        let datasets = if dataset == "sync" {
            crate::ALL_TUI_DATASETS
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        } else {
            vec![dataset.into()]
        };
        let label = format!("正在同步 {}…", self.page().title);
        self.spawn_sync(paths, config, user, datasets, options, &label);
    }

    fn style(&self, color: Ink) -> Style {
        if self.colored {
            Style::default().fg(color)
        } else {
            Style::default()
        }
    }

    fn draw(&mut self, frame: &mut Frame<'_>, offline: bool) {
        let area = frame.area();
        if area.width < 28 || area.height < 9 {
            frame.render_widget(Paragraph::new("请放大终端 · q 退出"), area);
            return;
        }
        let page = self.page();
        let legacy_notice = match page.dataset {
            "homework" if self.legacy_homework => Some(" 作业兼容已开启 · HTTP 明文"),
            "courseware" if self.legacy_courseware => Some(" 课件兼容已开启 · HTTP 明文"),
            _ => None,
        };
        let [header, notice, nav, body, summary, status, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(legacy_notice.is_some())),
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(u16::from(page.dataset == "grades" && area.height >= 10)),
            Constraint::Length(1),
            Constraint::Length(2),
        ])
        .areas(area);
        let mut header_spans = vec![
            Span::styled(
                " ◆ 交大自由行 CLI ",
                self.style(BLUE).add_modifier(Modifier::BOLD),
            ),
            Span::styled("│", self.style(FAINT)),
            Span::styled(
                if offline {
                    " 离线模式 "
                } else {
                    " 本地缓存优先 "
                },
                self.style(if offline { AMBER } else { GREEN }),
            ),
        ];
        if let Some(tag) = &self.update_notice {
            header_spans.push(Span::styled("│", self.style(FAINT)));
            header_spans.push(Span::styled(
                format!(" 发现新版 {tag} · 按 U 更新 "),
                self.style(CYAN).add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(header_spans)), header);
        if let Some(notice_text) = legacy_notice {
            frame.render_widget(Paragraph::new(notice_text).style(self.style(AMBER)), notice);
        }
        if area.width >= 112 {
            frame.render_widget(
                Tabs::new(
                    PAGES
                        .iter()
                        .enumerate()
                        .map(|(i, p)| format!(" {} {} ", (i + 1) % 10, p.title))
                        .collect::<Vec<_>>(),
                )
                .select(self.page)
                .style(self.style(MUTED))
                .highlight_style(
                    self.style(CYAN)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                )
                .divider(Span::styled("·", self.style(FAINT))),
                nav,
            );
        } else {
            frame.render_widget(
                Paragraph::new(format!(
                    " ‹ {} ({}/{}) ›",
                    page.title,
                    self.page + 1,
                    PAGES.len()
                ))
                .style(self.style(BLUE).add_modifier(Modifier::BOLD)),
                nav,
            );
        }
        let title = if page.dataset == "rooms" && self.piano_mode {
            format!(
                " 学活{} · {} ",
                if self.piano_all {
                    "全部场地"
                } else {
                    "琴房"
                },
                self.piano_date
            )
        } else if page.dataset == "rooms" {
            self.room_key
                .as_deref()
                .and_then(room_query)
                .map(|(_, id, week)| {
                    let name = crate::BUILDINGS
                        .iter()
                        .find(|(bid, _)| *bid == id)
                        .map(|(_, name)| *name)
                        .unwrap_or(id);
                    format!(" 教室 · {name} · 第 {week} 周 ")
                })
                .unwrap_or_else(|| " 教室 ".into())
        } else if page.dataset == "courses" && self.schedule.calendar {
            format!(" 周历 · 第 {} 周 ", self.schedule.active_week())
        } else if page.dataset == "courses" {
            format!(" 课表列表 · {} 条 ", self.visible.len())
        } else {
            format!(" {} · {} 条 ", page.title, self.visible.len())
        };
        let frame_block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.style(if self.detail.is_some() { FAINT } else { BLUE }))
            .title(Span::styled(
                title,
                self.style(TEXT).add_modifier(Modifier::BOLD),
            ));
        if self.visible.is_empty() {
            let message = if !self.filter.is_empty() {
                "没有符合筛选的记录。"
            } else if self.info.is_empty() {
                "暂无记录。"
            } else {
                &self.info
            };
            frame.render_widget(
                Paragraph::new(message)
                    .style(self.style(MUTED))
                    .wrap(Wrap { trim: true })
                    .block(frame_block),
                body,
            );
        } else if page.dataset == "courses" && self.schedule.calendar {
            let grid = frame_block.inner(body);
            frame.render_widget(frame_block, body);
            schedule_grid::draw(frame, grid, self);
        } else if page.dataset == "rooms" && self.piano_mode {
            let grid = frame_block.inner(body);
            frame.render_widget(frame_block, body);
            rooms_grid::draw_piano(frame, grid, self);
        } else if page.dataset == "rooms" {
            let grid = frame_block.inner(body);
            frame.render_widget(frame_block, body);
            rooms_grid::draw(frame, grid, self);
        } else {
            let columns: Vec<_> = if body.width >= 52 {
                (0..page.fields.len()).collect()
            } else {
                match page.dataset {
                    "homework" | "phyvlab" => vec![0, 3],
                    "calendar" => vec![1, 2],
                    _ => vec![0, 1],
                }
            };
            let colored = self.colored;
            let data = self.visible.iter().map(|&i| {
                let row = &self.rows[i];
                let current_week = page.dataset == "calendar" && row[1].ends_with(" 本周");
                let overdue = self.homework_overdue.get(i).copied().unwrap_or(false);
                Row::new(columns.iter().map(|&j| {
                    let color = if page.dataset == "homework" && page.fields[j].0 == "subStatus" {
                        if overdue {
                            Some(MUTED)
                        } else {
                            submission_color(&row[j])
                        }
                    } else if page.dataset == "phyvlab" && page.fields[j].0 == "status_label" {
                        submission_color(&row[j])
                    } else if page.dataset == "mail" && page.fields[j].0 == "is_read" {
                        Some(if row[j] == "已读" { GREEN } else { RED })
                    } else if current_week {
                        Some(GREEN)
                    } else {
                        Some(TEXT)
                    };
                    let style = color
                        .filter(|_| colored)
                        .map_or_else(Style::default, |color| Style::default().fg(color));
                    Cell::new(row[j].as_str()).style(style)
                }))
            });
            let headers = Row::new(columns.iter().map(|&i| page.fields[i].1))
                .style(self.style(CYAN).add_modifier(Modifier::BOLD));
            let layout: Vec<Constraint> = columns
                .iter()
                .enumerate()
                .map(|(pos, &col)| {
                    if page.dataset == "mail" {
                        match page.fields[col].0 {
                            "is_read" => Constraint::Length(6),
                            "subject" => Constraint::Fill(3),
                            "sender" => Constraint::Fill(2),
                            "has_attachments" => Constraint::Length(6),
                            "sent_at" => Constraint::Length(19),
                            _ => Constraint::Fill(1),
                        }
                    } else {
                        Constraint::Fill(if pos == 0 && page.dataset != "calendar" {
                            2
                        } else {
                            1
                        })
                    }
                })
                .collect();
            let highlight = if colored {
                Style::default()
                    .bg(SELECTION)
                    .fg(TEXT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::REVERSED)
            };
            let table = Table::new(data, layout)
                .header(headers)
                .block(frame_block)
                .row_highlight_style(highlight)
                .highlight_symbol("› ");
            frame.render_stateful_widget(table, body, &mut self.selection);
        }
        if page.dataset == "grades" && summary.height > 0 {
            frame.render_widget(
                Paragraph::new(self.grade_summary.as_str()).style(self.style(BLUE)),
                summary,
            );
        }
        let caption = if !self.status.is_empty() {
            &self.status
        } else if self.visible.is_empty() {
            ""
        } else {
            &self.info
        };
        frame.render_widget(
            Paragraph::new(caption).style(self.style(if self.worker.is_some() {
                AMBER
            } else {
                GREEN
            })),
            status,
        );
        let help = if self.editing {
            format!("/ {}  ·  Enter 确认  Esc 清除", self.filter)
        } else if self.detail.is_some() {
            let dl = if !offline
                && matches!(page.dataset, "homework" | "courseware" | "phyvlab" | "mail")
            {
                "   d 下载"
            } else {
                ""
            };
            format!("j/k/↑↓ 滚动   Home/End 首尾{dl}   Esc 返回   q 退出")
        } else if page.dataset == "courses" {
            let primary = if self.schedule.calendar {
                "v 列表   +/- 周次   [/] 看日期"
            } else {
                "v 周历"
            };
            let sync = if offline { "" } else { "   r 同步" };
            format!("{primary}   ↑↓ 选课   Enter 详情   / 筛选{sync}   q 退出")
        } else if page.dataset == "rooms" && self.piano_mode {
            if offline {
                "p 教学楼   a 全部/琴房   +/- 日期   Enter 详情   / 筛选   ↑↓ 选行   q 退出"
            } else {
                "p 教学楼   a 全部/琴房   +/- 日期   r 查琴房   Enter 详情   / 筛选   ↑↓ 选行   q 退出"
            }
            .into()
        } else if page.dataset == "rooms" {
            if offline {
                "p 琴房   b/B 楼宇   +/- 周次   [/] 看日期   ↑↓ 选教室   q 退出"
            } else {
                "p 琴房   b/B 楼宇   +/- 周次   [/] 看日期   r 查教室   ↑↓ 选教室   q 退出"
            }
            .into()
        } else if page.dataset == "homework" && !offline {
            "↑↓ 选行   Enter 详情   d 下附件(下载文件夹)   u 上传   / 筛选   r 同步   q 退出".into()
        } else if page.dataset == "mail" && !offline {
            "↑↓ 选邮件   Enter 读信   d 下附件(下载文件夹)   / 筛选   r 同步   q 退出".into()
        } else if page.dataset == "courseware" && !offline {
            "↑↓ 选文件   / 筛选   d 下载至下载文件夹   r 同步   q 退出".into()
        } else if page.dataset == "phyvlab" && !offline {
            "↑↓ 选行   Enter 详情   l 登录   d 下附件(下载文件夹)   / 筛选   r 同步   q 退出".into()
        } else if offline {
            "←→/Tab 切页   ↑↓ 选行   Enter 详情   / 筛选   q 退出".into()
        } else {
            "←→/Tab 切页   ↑↓ 选行   Enter 详情   / 筛选   l 登录   r 同步   q 退出".into()
        };
        frame.render_widget(
            Paragraph::new(help)
                .wrap(Wrap { trim: false })
                .style(self.style(MUTED)),
            controls,
        );
        let cyan_style = self.style(CYAN);
        let title_style = self.style(TEXT).add_modifier(Modifier::BOLD);
        let colored = self.colored;
        if let Some((content, scroll)) = self.detail.as_mut() {
            let [_, box_area, _] = Layout::vertical([
                Constraint::Percentage(12),
                Constraint::Percentage(76),
                Constraint::Percentage(12),
            ])
            .areas(body);
            let [_, box_area, _] = Layout::horizontal([
                Constraint::Percentage(8),
                Constraint::Percentage(84),
                Constraint::Percentage(8),
            ])
            .areas(box_area);
            frame.render_widget(Clear, box_area);
            let inner_width = usize::from(box_area.width.saturating_sub(2).max(1));
            let inner_height = usize::from(box_area.height.saturating_sub(2).max(1));
            let total_lines: usize = content
                .split('\n')
                .map(|line| {
                    let w = unicode_width::UnicodeWidthStr::width(line);
                    w.max(1).div_ceil(inner_width)
                })
                .sum();
            let max_scroll = total_lines
                .saturating_sub(inner_height)
                .min(u16::MAX as usize) as u16;
            self.detail_max_scroll = max_scroll;
            if *scroll > max_scroll {
                *scroll = max_scroll;
            }
            let clamped_scroll = *scroll;
            let content_ref = content.as_str();
            let text = if matches!(page.dataset, "homework" | "phyvlab") {
                const LABELS: &[&str] = &["提交状态  ", "状态  "];
                let due = (page.dataset == "homework")
                    .then(|| {
                        content_ref
                            .lines()
                            .find_map(|line| line.strip_prefix("截止  "))
                    })
                    .flatten();
                let current = now();
                Text::from(
                    content_ref
                        .lines()
                        .map(|line| {
                            if let Some((label, status)) = LABELS
                                .iter()
                                .find_map(|label| line.strip_prefix(label).map(|s| (*label, s)))
                                && let Some(color) = homework_submission_color(status, due, current)
                            {
                                let style = if colored {
                                    Style::default().fg(color)
                                } else {
                                    Style::default()
                                };
                                return Line::from(vec![
                                    Span::raw(label),
                                    Span::styled(status, style),
                                ]);
                            }
                            Line::raw(line)
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                Text::from(content_ref)
            };
            frame.render_widget(
                Paragraph::new(text)
                    .scroll((clamped_scroll, 0))
                    .block(
                        Block::bordered()
                            .border_type(BorderType::Rounded)
                            .border_style(cyan_style)
                            .title(Span::styled(format!(" {}详情 ", page.title), title_style)),
                    )
                    .wrap(Wrap { trim: false }),
                box_area,
            );
        }
    }
}

fn piano_options(date: jiff::civil::Date) -> BTreeMap<String, String> {
    let mut options = BTreeMap::new();
    options.insert("date".into(), date.to_string());
    options
}

fn room_query(key: &str) -> Option<(&str, &str, u8)> {
    let (term, rest) = key.strip_prefix("rooms:")?.split_once(':')?;
    let (building, week) = rest.split_once(':')?;
    Some((term, building, week.parse().ok()?))
}

fn latest_room_key(db: &Database, account: i64) -> Result<Option<String>> {
    Ok(db
        .sync_status(account)?
        .iter()
        .filter(|row| {
            row["dataset"]
                .as_str()
                .is_some_and(|s| s.starts_with("rooms:"))
                && row["last_success_at"].is_number()
        })
        .max_by_key(|row| row["last_success_at"].as_i64())
        .and_then(|row| row["dataset"].as_str().map(str::to_owned)))
}

fn time_label(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .map(|t| {
            t.to_zoned(campus_core::calendar::school_zone())
                .strftime("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn value_for(key: &str, row: &Value) -> String {
    match key {
        "weekday" => ["—", "周一", "周二", "周三", "周四", "周五", "周六", "周日"]
            .get((row["location_index"].as_u64().unwrap_or(0) % 8) as usize)
            .unwrap()
            .to_string(),
        "slot" => (row["location_index"].as_u64().unwrap_or(0) / 8 + 1).to_string(),
        "subStatus" => campus_core::parse::homework_status(row).into(),
        "is_read" => {
            if row["is_read"].as_bool() == Some(true) {
                "已读".into()
            } else {
                "未读".into()
            }
        }
        "has_attachments" => {
            if let Some(n) = row["attachments"]
                .as_array()
                .map(Vec::len)
                .filter(|n| *n > 0)
            {
                format!("{n} 个")
            } else if row["has_attachments"].as_bool() == Some(true) {
                "有".into()
            } else {
                "—".into()
            }
        }
        "week" => format!("第 {} 周", crate::output::cell(&row[key])),
        "file_count" => row["nodes"].as_array().map_or(0, Vec::len).to_string(),
        "last_attempt_at" | "last_success_at" => row[key]
            .as_i64()
            .map(time_label)
            .unwrap_or_else(|| "—".into()),
        "reason" => row[key].as_str().map(sync_reason).unwrap_or_default(),
        "status" => match row[key].as_str() {
            Some("success") => "成功".into(),
            Some("failed") => "失败".into(),
            Some("needs_user_action") => "需处理".into(),
            _ => crate::output::cell(&row[key]),
        },
        "course_name" => ["course_name", "courseName", "name", "title"]
            .iter()
            .find_map(|k| row[k].as_str())
            .map(crate::output::clean)
            .unwrap_or_default(),
        _ => crate::output::cell(&row[key]),
    }
}

fn sync_reason(reason: &str) -> String {
    crate::output::reason_label(reason)
        .map(str::to_owned)
        .unwrap_or_else(|| crate::output::clean(reason))
}

fn summarize_download(result: Result<Vec<Value>>) -> String {
    match result {
        Ok(rows) => {
            if rows.len() > 1 {
                if let Some(path) = rows.first().and_then(|v| v["path"].as_str()) {
                    return format!(
                        "已下载 {} 个文件（首个：{}）",
                        rows.len(),
                        crate::output::clean(path)
                    );
                }
                return format!("已下载 {} 个文件。", rows.len());
            }
            if let Some(path) = rows.first().and_then(|v| v["path"].as_str()) {
                return format!("已下载 {}", crate::output::clean(path));
            }
            "下载完成。".into()
        }
        Err(e) => crate::output::friendly_error(&e),
    }
}

fn summarize(result: Result<Vec<Value>>) -> String {
    match result {
        Ok(rows) => {
            let failures = rows
                .iter()
                .filter(|r| r["status"] != "success")
                .collect::<Vec<_>>();
            if failures.is_empty() {
                format!("同步完成 · {} 项成功", rows.len())
            } else {
                format!(
                    "{} 项成功 · {} 项失败 · {}",
                    rows.len() - failures.len(),
                    failures.len(),
                    failures[0]["reason"]
                        .as_str()
                        .map(sync_reason)
                        .unwrap_or_default()
                )
            }
        }
        Err(e) => crate::output::friendly_error(&e),
    }
}

fn unquote_tui_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn prompt_homework_upload(
    db: &mut Database,
    paths: &Paths,
    config: &Config,
    user: &str,
    id: &str,
    title: &str,
) -> Result<Option<usize>> {
    use std::io::Write;

    eprintln!("作业上传提交：{title}（ID: {id}）");
    eprintln!("说明：学校课程平台规则为默认覆盖上次提交；支持直接拖入文件到终端。");

    let mut files = Vec::new();
    loop {
        if files.is_empty() {
            eprint!("拖入或输入第 1 个文件路径（直接 Enter 取消）: ");
        } else {
            eprint!(
                "继续添加第 {} 个文件（可选，直接 Enter 进入下一步）: ",
                files.len() + 1
            );
        }
        io::stderr().flush().map_err(storage)?;
        let mut line = String::new();
        io::stdin().read_line(&mut line).map_err(storage)?;
        let raw_path = unquote_tui_path(&line);
        if raw_path.is_empty() {
            if files.is_empty() {
                return Ok(None);
            }
            break;
        }
        let path = std::path::PathBuf::from(&raw_path);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                if meta.len() > 100 * 1024 * 1024 {
                    eprintln!("文件超过 100 MiB 上限：{raw_path}");
                } else {
                    files.push(path);
                }
            }
            Ok(_) => eprintln!("目标不是普通文件：{raw_path}"),
            Err(_) => eprintln!("未找到文件：{raw_path}"),
        }
    }

    eprint!("作答文本 / 提交说明（可选，直接 Enter 跳过）: ");
    io::stderr().flush().map_err(storage)?;
    let mut content = String::new();
    io::stdin().read_line(&mut content).map_err(storage)?;
    let content = content.trim().to_owned();

    crate::transfer::homework_submit(db, paths, config, user, id, &files, &content, false)?;
    Ok(Some(files.len()))
}

#[cfg(test)]
mod tests {
    use super::unquote_tui_path;

    #[test]
    fn strips_matching_quotes_around_dragged_paths() {
        assert_eq!(
            unquote_tui_path("  \"C:\\tmp\\a b.pdf\" \n"),
            "C:\\tmp\\a b.pdf"
        );
        assert_eq!(unquote_tui_path("'/tmp/报告 1.pdf'"), "/tmp/报告 1.pdf");
        assert_eq!(unquote_tui_path("relative/file.txt"), "relative/file.txt");
    }
}
