//! Network work is explicit. The offline CLI never constructs a runtime or vault.
use campus_core::{Error, Result};
use campus_db::{
    Database,
    config::Config,
    paths::{Paths, SyncLock},
    vault::Vault,
};
use campus_net::{
    Endpoints, SchoolTransport,
    auth::SsoLogin,
    fetch::Fetcher,
    phyvlab::{PhyVlabClient, SessionOutcome},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub fn endpoints(config: &Config) -> Result<Endpoints> {
    let mut e = Endpoints::default();
    e.legacy_homework = config.get("homework.legacy_http").as_deref() != Some("off");
    e.legacy_courseware = config.get("courseware.legacy_http").as_deref() != Some("off");
    e.bypass_proxy = config.get("network.proxy").as_deref() != Some("system");
    for key in [
        "mis",
        "sso",
        "aa",
        "calendar",
        "smart",
        "headcount",
        "phyvlab",
        "mail",
        "xshdzx",
    ] {
        if let Some(v) = config.get(&format!("endpoints.{key}")) {
            e.configure(key, &v)?;
        }
    }
    Ok(e)
}
pub fn vault(paths: &Paths, config: &Config) -> Result<Vault> {
    let pass = std::env::var("CAMPUS_PORTAL_PASSPHRASE")
        .ok()
        .map(zeroize::Zeroizing::new);
    Vault::open(
        paths,
        &config
            .get("vault.backend")
            .unwrap_or_else(|| "keyring".into()),
        pass.as_deref().map(String::as_str),
    )
}
pub fn load_transport_jar(
    db: &Database,
    paths: &Paths,
    config: &Config,
    account: Option<i64>,
    jar: &str,
) -> Result<(SchoolTransport, Option<Vault>)> {
    let stored = account.map(|id| db.session(id, jar)).transpose()?.flatten();
    let (bytes, v) = if let Some((c, n)) = stored {
        let v = vault(paths, config)?;
        let b = v.open_secret(&format!("session:{}:{jar}", account.unwrap()), &c, &n)?;
        (Some(b), Some(v))
    } else {
        (None, None)
    };
    Ok((
        SchoolTransport::new(endpoints(config)?, bytes.as_deref().map(Vec::as_slice))?,
        v,
    ))
}
pub fn save_transport_jar(
    db: &Database,
    transport: &SchoolTransport,
    vault: &Vault,
    account: i64,
    jar: &str,
    now: i64,
) -> Result<()> {
    let b = transport.cookies()?;
    let name = format!("session:{account}:{jar}");
    if let Some((c, n)) = db.session(account, jar)?
        && vault.open_secret(&name, &c, &n)?.as_slice() == b.as_slice()
    {
        return Ok(());
    }
    let (c, n) = vault.seal(&name, &b)?;
    db.save_session(account, jar, &c, &n, now)
}
pub fn load_transport(
    db: &Database,
    paths: &Paths,
    config: &Config,
    account: Option<i64>,
) -> Result<(SchoolTransport, Option<Vault>)> {
    load_transport_jar(db, paths, config, account, "school")
}
pub fn save_transport(
    db: &Database,
    transport: &SchoolTransport,
    vault: &Vault,
    account: i64,
    now: i64,
) -> Result<()> {
    save_transport_jar(db, transport, vault, account, "school", now)
}
pub fn load_phyvlab_credentials(
    db: &Database,
    vault: &Vault,
    user: &str,
) -> Result<Option<(String, zeroize::Zeroizing<String>)>> {
    let name = format!("phyvlab:cred:{user}");
    let Some(raw) = vault.secret_string(db, &name)? else {
        return Ok(None);
    };
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|_| Error::Malformed("saved phyvlab credentials"))?;
    let Some(u) = parsed["username"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(p) = parsed["password"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    Ok(Some((u.to_owned(), zeroize::Zeroizing::new(p.to_owned()))))
}
pub fn save_phyvlab_credentials(
    db: &Database,
    vault: &Vault,
    account: i64,
    user: &str,
    lab_user: &str,
    lab_pass: &str,
) -> Result<()> {
    let payload =
        zeroize::Zeroizing::new(json!({"username": lab_user, "password": lab_pass}).to_string());
    vault.save_secret_string(db, &format!("phyvlab:cred:{user}"), Some(&payload))?;
    db.set_pref(&format!("phyvlab:{account}"), "username", Some(lab_user))
}
pub fn clear_phyvlab_credentials(
    db: &Database,
    vault: &Vault,
    account: i64,
    user: &str,
) -> Result<()> {
    vault.save_secret_string(db, &format!("phyvlab:cred:{user}"), None)?;
    db.set_pref(&format!("phyvlab:{account}"), "username", None)
}
pub async fn sync(
    db: &mut Database,
    paths: &Paths,
    config: &Config,
    user: Option<&str>,
    datasets: &[String],
    options: &BTreeMap<String, String>,
    now: i64,
) -> Result<Vec<Value>> {
    let _lock = SyncLock::acquire(paths)?;
    let private = datasets
        .iter()
        .any(|s| !matches!(s.as_str(), "calendar" | "rooms_piano"));
    let account = if private {
        Some(db.account(user.ok_or(Error::SessionExpired)?)?)
    } else {
        None
    };
    let mut secret: Option<Vault> = None;
    let mut reports = Vec::new();
    let other_datasets: Vec<String> = datasets
        .iter()
        .filter(|s| s.as_str() != "phyvlab")
        .cloned()
        .collect();
    let want_phyvlab = datasets.iter().any(|s| s == "phyvlab");

    let other_prep = if !other_datasets.is_empty() {
        let stored = account
            .map(|id| db.session(id, "school"))
            .transpose()?
            .flatten();
        let bytes = if let Some((c, n)) = stored {
            let v = secret.get_or_insert(vault(paths, config)?);
            Some(v.open_secret(&format!("session:{}:school", account.unwrap()), &c, &n)?)
        } else {
            None
        };
        let transport =
            SchoolTransport::new(endpoints(config)?, bytes.as_deref().map(Vec::as_slice))?;
        let cached_mail: std::collections::HashMap<String, Value> = if let Some(id) = account
            && other_datasets.iter().any(|d| d == "mail")
        {
            db.rows(id, "mail")?
                .into_iter()
                .filter_map(|row| {
                    let mid = row["id"].as_str()?.to_owned();
                    Some((mid, row))
                })
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let saved_password = if let Some(u) = user {
            if let Some(v) = secret.as_ref() {
                v.password(db, u).ok().flatten()
            } else {
                None
            }
        } else {
            None
        };
        Some((transport, cached_mail, saved_password))
    } else {
        None
    };

    let phyvlab_prep = if want_phyvlab {
        let id = account.ok_or(Error::SessionExpired)?;
        let u = user.ok_or(Error::SessionExpired)?;
        let stored = db.session(id, "phyvlab")?;
        let bytes = if let Some((c, n)) = stored {
            let v = secret.get_or_insert(vault(paths, config)?);
            Some(v.open_secret(&format!("session:{id}:phyvlab"), &c, &n)?)
        } else {
            None
        };
        let transport =
            SchoolTransport::new(endpoints(config)?, bytes.as_deref().map(Vec::as_slice))?;
        let v = secret.get_or_insert(vault(paths, config)?);
        let creds = load_phyvlab_credentials(db, v, u)?;
        let cached_details: std::collections::HashMap<
            i64,
            campus_core::phyvlab::PhyVlabAssignmentDetail,
        > = db
            .rows(id, "phyvlab")?
            .into_iter()
            .filter_map(|row| {
                let act: campus_core::phyvlab::PhyVlabActivity =
                    serde_json::from_value(row).ok()?;
                Some((act.id, act.detail?))
            })
            .collect();
        Some((id, transport, creds, cached_details))
    } else {
        None
    };

    let other_fut = async {
        let (transport, cached_mail, saved_password) = other_prep.as_ref()?;
        let source = NetworkSource {
            fetcher: Fetcher { transport },
            user: user.unwrap_or(""),
            saved_password: saved_password.as_deref().map(String::as_str),
            cached_mail,
        };
        Some(run_batch(&source, &other_datasets, options).await)
    };

    let phyvlab_fut = async {
        let (_, transport, creds, cached_details) = phyvlab_prep.as_ref()?;
        Some(fetch_phyvlab_network(transport, creds.as_ref(), cached_details).await)
    };

    let (other_out, phyvlab_out) = tokio::join!(other_fut, phyvlab_fut);

    if let (Some((results, recovered_profile)), Some((transport, _, _))) = (other_out, other_prep) {
        if let Some(profile) = recovered_profile {
            let _ = db.save_account(&profile, now);
        }
        let mut synced_calendar_weeks: Option<Vec<campus_core::AcademicWeek>> = None;
        let courses_ok = results.iter().any(|(d, r)| d == "courses" && r.is_ok());
        for (d, result) in results {
            let id = if matches!(d.as_str(), "calendar" | "rooms_piano") {
                0
            } else {
                account.unwrap_or(0)
            };
            match result {
                Ok(rows) => {
                    if d == "calendar" {
                        synced_calendar_weeks = rows
                            .iter()
                            .map(|r| serde_json::from_value(r.clone()).ok())
                            .collect();
                    }
                    let key = cache_key(&d, options);
                    let changes = db.save(id, &key, &rows, now)?;
                    reports.push(
                        json!({"dataset":d,"status":"success","count":rows.len(),"changes":changes}),
                    );
                }
                Err(e) => {
                    let (status, reason) = classify_sync_error(&e);
                    db.failure(id, &cache_key(&d, options), status, reason, now)?;
                    reports.push(json!({"dataset":d,"status":status,"reason":reason}));
                }
            }
        }
        if courses_ok {
            let cal_weeks = synced_calendar_weeks.or_else(|| {
                db.rows(0, "calendar").ok().and_then(|rows| {
                    rows.into_iter()
                        .map(|r| serde_json::from_value(r).ok())
                        .collect()
                })
            });
            let week = cal_weeks
                .as_deref()
                .and_then(|w| campus_core::calendar::current_week(w, now))
                .map(|(_, w)| w);
            let week = match week {
                Some(w) => Some(w),
                None => (Fetcher {
                    transport: &transport,
                })
                .current_week()
                .await
                .ok(),
            };
            if let Some(week) = week {
                db.set_pref(
                    &format!("courses:{}", account.unwrap_or(0)),
                    "current_week",
                    Some(&week.to_string()),
                )?;
            }
        }
        if let Some(id) = account {
            let v = secret.get_or_insert(vault(paths, config)?);
            save_transport(db, &transport, v, id, now)?;
        }
    }

    if let (Some(outcome), Some((id, transport, _, _))) = (phyvlab_out, phyvlab_prep) {
        let v = secret.get_or_insert(vault(paths, config)?);
        save_transport_jar(db, &transport, v, id, "phyvlab", now)?;
        reports.push(persist_phyvlab_outcome(db, id, now, outcome)?);
    }

    reports.sort_by_key(|v| v["dataset"].as_str().unwrap_or("").to_owned());
    Ok(reports)
}

fn classify_sync_error(e: &Error) -> (&'static str, &'static str) {
    match e {
        Error::SessionExpired => ("needs_user_action", "session_expired"),
        Error::ActionRequired(reason) => ("needs_user_action", *reason),
        Error::Rejected(_) => ("needs_user_action", "login_required"),
        Error::SecureChannel => ("failed", "secure_channel"),
        Error::SmartLegacyHttp => ("failed", "smart_legacy_http"),
        Error::Malformed("smart entry redirect") => ("failed", "smart_entry_redirect"),
        Error::Malformed(_) => ("failed", "malformed_response"),
        _ => ("failed", "network"),
    }
}

enum PhyVlabNetResult {
    Success(Vec<Value>, Vec<Value>),
    Failure(&'static str, &'static str),
}

async fn fetch_phyvlab_network(
    transport: &SchoolTransport,
    creds: Option<&(String, zeroize::Zeroizing<String>)>,
    cached_details: &std::collections::HashMap<i64, campus_core::phyvlab::PhyVlabAssignmentDetail>,
) -> PhyVlabNetResult {
    let client = PhyVlabClient { transport };
    let creds_ref = creds.map(|(u, p)| (u.as_str(), p.as_str()));
    let (outcome, courses_html) = match client.establish_session_with_courses(creds_ref).await {
        Ok(res) => res,
        Err(e) => {
            if std::env::var_os("CAMPUS_PHYVLAB_DEBUG").is_some() {
                eprintln!("[phyvlab-debug] establish_session err={e:?}");
            }
            let (status, reason) = classify_sync_error(&e);
            return PhyVlabNetResult::Failure(status, reason);
        }
    };
    match outcome {
        SessionOutcome::Ready => {
            match client
                .fetch_all_with_courses_html(true, courses_html.as_deref())
                .await
            {
                Ok((courses, mut activities)) => {
                    for act in &mut activities {
                        if act.detail.is_none()
                            && let Some(prev) = cached_details.get(&act.id)
                        {
                            act.detail = Some(prev.clone());
                        }
                    }
                    let Ok(course_rows) = courses
                        .into_iter()
                        .map(serde_json::to_value)
                        .collect::<std::result::Result<Vec<_>, _>>()
                    else {
                        return PhyVlabNetResult::Failure("failed", "malformed_response");
                    };
                    let Ok(activity_rows) = activities
                        .into_iter()
                        .map(serde_json::to_value)
                        .collect::<std::result::Result<Vec<_>, _>>()
                    else {
                        return PhyVlabNetResult::Failure("failed", "malformed_response");
                    };
                    PhyVlabNetResult::Success(course_rows, activity_rows)
                }
                Err(e) => {
                    if std::env::var_os("CAMPUS_PHYVLAB_DEBUG").is_some() {
                        eprintln!("[phyvlab-debug] fetch_all err={e:?}");
                    }
                    let (status, reason) = classify_sync_error(&e);
                    PhyVlabNetResult::Failure(status, reason)
                }
            }
        }
        SessionOutcome::AccountRequired => {
            PhyVlabNetResult::Failure("needs_user_action", "account_required")
        }
        SessionOutcome::CaptchaRequired { .. } | SessionOutcome::CaptchaRejected => {
            PhyVlabNetResult::Failure("needs_user_action", "captcha_required")
        }
        SessionOutcome::CredentialsRejected => {
            PhyVlabNetResult::Failure("needs_user_action", "credentials_rejected")
        }
    }
}

fn persist_phyvlab_outcome(
    db: &mut Database,
    account: i64,
    now: i64,
    outcome: PhyVlabNetResult,
) -> Result<Value> {
    match outcome {
        PhyVlabNetResult::Success(course_rows, activity_rows) => {
            db.save(account, "phyvlab_courses", &course_rows, now)?;
            let changes = db.save(account, "phyvlab", &activity_rows, now)?;
            Ok(json!({
                "dataset": "phyvlab",
                "status": "success",
                "count": activity_rows.len(),
                "changes": changes
            }))
        }
        PhyVlabNetResult::Failure(status, reason) => {
            db.failure(account, "phyvlab", status, reason, now)?;
            Ok(json!({"dataset": "phyvlab", "status": status, "reason": reason}))
        }
    }
}

pub fn cache_key(dataset: &str, options: &BTreeMap<String, String>) -> String {
    if dataset == "rooms" {
        format!(
            "rooms:{}:{}:{}",
            options.get("term").map(String::as_str).unwrap_or("current"),
            options.get("building").map(String::as_str).unwrap_or("1"),
            options.get("week").map(String::as_str).unwrap_or("1")
        )
    } else if dataset == "rooms_piano" {
        format!(
            "rooms_piano:{}",
            options.get("date").map(String::as_str).unwrap_or("today")
        )
    } else {
        dataset.into()
    }
}

trait SyncSource {
    async fn fetch(&self, dataset: &str, options: &BTreeMap<String, String>) -> Result<Vec<Value>>;
    async fn recover(&self, need_aa: bool) -> Result<Option<campus_core::Profile>>;
}
struct NetworkSource<'a> {
    fetcher: Fetcher<'a>,
    user: &'a str,
    saved_password: Option<&'a str>,
    cached_mail: &'a std::collections::HashMap<String, Value>,
}
impl SyncSource for NetworkSource<'_> {
    async fn fetch(&self, dataset: &str, options: &BTreeMap<String, String>) -> Result<Vec<Value>> {
        if dataset == "mail" {
            self.fetcher.mail_dataset_with_cache(self.cached_mail).await
        } else {
            self.fetcher.fetch(dataset, options).await
        }
    }
    async fn recover(&self, need_aa: bool) -> Result<Option<campus_core::Profile>> {
        let login = SsoLogin {
            transport: self.fetcher.transport,
        };
        if let Ok(campus_net::auth::LoginState::Active(profile)) =
            login.challenge(self.user, false).await
        {
            if need_aa {
                let _ = login.link_academic().await;
            }
            return Ok(Some(profile));
        }
        let password = self.saved_password.ok_or(Error::SessionExpired)?;
        let profile = login.automatic(self.user, password).await?;
        if need_aa {
            let _ = login.link_academic().await;
        }
        Ok(Some(profile))
    }
}
async fn run_batch(
    source: &impl SyncSource,
    datasets: &[String],
    options: &BTreeMap<String, String>,
) -> (
    Vec<(String, Result<Vec<Value>>)>,
    Option<campus_core::Profile>,
) {
    let first = stream::iter(datasets.iter().cloned().map(|d| async move {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            source.fetch(&d, options),
        )
        .await
        .unwrap_or(Err(Error::Network));
        (d, result)
    }))
    .buffer_unordered(8)
    .collect::<Vec<_>>()
    .await;
    let expired_datasets: Vec<&str> = first
        .iter()
        .filter(|(_, r)| matches!(r, Err(Error::SessionExpired)))
        .map(|(d, _)| d.as_str())
        .collect();
    let need_aa = expired_datasets
        .iter()
        .any(|d| matches!(*d, "courses" | "grades" | "grade_types" | "exams" | "rooms"));
    let (recovered_profile, recovery_err) = if !expired_datasets.is_empty() {
        match source.recover(need_aa).await {
            Ok(profile) => (profile, None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, None)
    };
    let recovered = !expired_datasets.is_empty() && recovery_err.is_none();
    let results = stream::iter(first.into_iter().map(|(d, result)| {
        let err_kind = recovery_err.as_ref().map(|e| match e {
            Error::Rejected(msg) => Error::Rejected(msg),
            Error::SessionExpired => Error::SessionExpired,
            Error::ActionRequired(r) => Error::ActionRequired(r),
            Error::SecureChannel => Error::SecureChannel,
            _ => Error::Network,
        });
        async move {
            let result = if recovered && matches!(result, Err(Error::SessionExpired)) {
                tokio::time::timeout(
                    std::time::Duration::from_secs(300),
                    source.fetch(&d, options),
                )
                .await
                .unwrap_or(Err(Error::Network))
            } else if matches!(result, Err(Error::SessionExpired))
                && let Some(err) = err_kind
            {
                Err(err)
            } else {
                result
            };
            (d, result)
        }
    }))
    .buffer_unordered(8)
    .collect()
    .await;
    (results, recovered_profile)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct Fake {
        logins: Cell<usize>,
        fetches: Cell<usize>,
        accept_login: bool,
    }
    impl SyncSource for Fake {
        async fn fetch(&self, _: &str, _: &BTreeMap<String, String>) -> Result<Vec<Value>> {
            self.fetches.set(self.fetches.get() + 1);
            tokio::task::yield_now().await;
            if self.logins.get() > 0 && self.accept_login {
                Ok(Vec::new())
            } else {
                Err(Error::SessionExpired)
            }
        }
        async fn recover(&self, _need_aa: bool) -> Result<Option<campus_core::Profile>> {
            self.logins.set(self.logins.get() + 1);
            if self.accept_login {
                Ok(None)
            } else {
                Err(Error::Rejected("captcha required"))
            }
        }
    }
    #[tokio::test]
    async fn concurrent_expiry_causes_one_relogin() {
        let source = Fake {
            logins: Cell::new(0),
            fetches: Cell::new(0),
            accept_login: true,
        };
        let (results, _) = run_batch(
            &source,
            &["courses".into(), "grades".into(), "exams".into()],
            &BTreeMap::new(),
        )
        .await;
        assert_eq!(source.logins.get(), 1);
        assert_eq!(source.fetches.get(), 6);
        assert!(results.iter().all(|(_, r)| r.is_ok()));
    }
    #[tokio::test]
    async fn rejected_login_is_not_replayed() {
        let source = Fake {
            logins: Cell::new(0),
            fetches: Cell::new(0),
            accept_login: false,
        };
        let (results, _) = run_batch(
            &source,
            &["courses".into(), "grades".into()],
            &BTreeMap::new(),
        )
        .await;
        assert_eq!(source.logins.get(), 1);
        assert_eq!(source.fetches.get(), 2);
        assert!(results.iter().all(|(_, r)| r.is_err()));
    }
    #[test]
    fn rooms_have_distinct_cache_keys() {
        let mut a = BTreeMap::new();
        a.insert("building".into(), "1".into());
        let mut b = a.clone();
        b.insert("week".into(), "2".into());
        assert_ne!(cache_key("rooms", &a), cache_key("rooms", &b));
    }

    #[test]
    fn phyvlab_credentials_session_jar_and_error_classification_are_isolated() {
        assert_eq!(
            classify_sync_error(&Error::ActionRequired("captcha_required")),
            ("needs_user_action", "captcha_required")
        );
        assert_eq!(
            classify_sync_error(&Error::ActionRequired("account_required")),
            ("needs_user_action", "account_required")
        );

        let root = std::env::temp_dir().join(format!(
            "campus-sync-phyvlab-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = Paths {
            data: root.join("data"),
            config: root.join("config"),
            cache: root.join("cache"),
            state: root.join("state"),
            runtime: root.join("runtime"),
        };
        let mut config = Config::default();
        config.values.insert("vault.backend".into(), "file".into());
        let db = Database::open(&paths.database()).unwrap();
        let account = db
            .save_account(
                &campus_core::Profile {
                    student_id: "u1".into(),
                    name: "测试".into(),
                    identity: "学生".into(),
                    department: "学院".into(),
                },
                1,
            )
            .unwrap();
        let v = vault(&paths, &config).unwrap();
        save_phyvlab_credentials(&db, &v, account, "u1", "lab-u1", "lab-p1").unwrap();
        let creds = load_phyvlab_credentials(&db, &v, "u1").unwrap().unwrap();
        assert_eq!(creds.0, "lab-u1");
        assert_eq!(creds.1.as_str(), "lab-p1");
        assert_eq!(
            db.pref(&format!("phyvlab:{account}"), "username")
                .unwrap()
                .as_deref(),
            Some("lab-u1")
        );

        let school_transport = SchoolTransport::new(Endpoints::default(), None).unwrap();
        let phy_transport = SchoolTransport::new(Endpoints::default(), None).unwrap();
        save_transport(&db, &school_transport, &v, account, 10).unwrap();
        save_transport_jar(&db, &phy_transport, &v, account, "phyvlab", 10).unwrap();
        assert!(db.session(account, "school").unwrap().is_some());
        assert!(db.session(account, "phyvlab").unwrap().is_some());

        db.clear_session_jar(account, "phyvlab").unwrap();
        assert!(db.session(account, "school").unwrap().is_some());
        assert!(db.session(account, "phyvlab").unwrap().is_none());

        clear_phyvlab_credentials(&db, &v, account, "u1").unwrap();
        assert!(load_phyvlab_credentials(&db, &v, "u1").unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_http_defaults_on_and_respects_explicit_off() {
        let mut config = Config::default();
        let default_ep = endpoints(&config).unwrap();
        assert!(default_ep.legacy_homework);
        assert!(default_ep.legacy_courseware);

        config
            .values
            .insert("homework.legacy_http".into(), "off".into());
        config
            .values
            .insert("courseware.legacy_http".into(), "off".into());
        let off_ep = endpoints(&config).unwrap();
        assert!(!off_ep.legacy_homework);
        assert!(!off_ep.legacy_courseware);

        config
            .values
            .insert("homework.legacy_http".into(), "on".into());
        let mixed_ep = endpoints(&config).unwrap();
        assert!(mixed_ep.legacy_homework);
        assert!(!mixed_ep.legacy_courseware);
    }
}
