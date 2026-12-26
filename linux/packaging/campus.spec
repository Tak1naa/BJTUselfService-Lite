Name: campus-bjtu
Version: 1.1.1
Release: 1%{?dist}
Summary: 交大自由行 CLI (campus) - Offline-first BJTU campus CLI
License: MIT
Source0: campus-files.tar.gz
BuildArch: x86_64
AutoReqProv: no
# Cargo already stripped this static executable. Keep the exact tested bytes.
%global __strip /bin/true
%description
Linux-native BJTU self-service CLI with an offline SQLite cache.
%prep
%build
%install
mkdir -p %{buildroot}
tar -xzf %{SOURCE0} -C %{buildroot}
%files
/usr/bin/campus
/usr/share/bash-completion/completions/campus
/usr/share/zsh/site-functions/_campus
/usr/share/fish/vendor_completions.d/campus.fish
/usr/share/doc/campus-bjtu/
/usr/share/man/man1/campus.1*

%changelog
* Sat Dec 26 2026 BJTU campus contributors - 1.1.1-1
- Recover expired smart teaching sessions before parsing assignment redirects.

* Wed Dec 23 2026 BJTU campus contributors - 1.1.0-1
- Add student activity center piano room query (campus rooms piano & TUI p/a toggle), default direct BJTU proxy bypass (network.proxy), unified default password remember and Downloads directory, TUI Esc safety and concurrency/cache speedups, and adapt to updated BJTU legacy smart redirect (/ve/s.shtml, casAuth.ashx) and closed course-selection schedule pages

* Tue Nov 24 2026 BJTU campus contributors - 1.0.2-1
- Replace PowerShell Expand-Archive with pure-Rust in-memory ZIP extraction, strip Windows verbatim \\?\ prefix on self-update path, and fix update archive error guidance

* Mon Nov 23 2026 BJTU campus contributors - 1.0.1-1
- Add Wine/restricted-Windows cscript shortcut fallback, widen public timeout + single GET transient retry, show last_attempt_at on sync tab, and align default CLI sync datasets

* Sun Nov 22 2026 BJTU campus contributors - 1.0.0-1
- Graduate to 1.0.0 first official CLI release (mail inbox/attachments, Downloads default, friendly Chinese errors)

* Sat Nov 21 2026 BJTU campus contributors - 0.1.12-1
- Add homework detail attachment downloads (teacher & submitted), homework upload/submit, first-run login & auto-sync across all tabs, and optional Windows desktop shortcut with icon.

* Fri Nov 20 2026 BJTU campus contributors - 0.1.11-1
- Sort homework with unsubmitted items first by deadline and dim overdue unsubmitted status in gray.

* Fri Nov 20 2026 BJTU campus contributors - 0.1.10-1
- Supply GeoTrust G2 CN 2022 intermediate CA hint for *.bjtu.edu.cn when server omits intermediates.

* Thu Nov 19 2026 BJTU campus contributors - 0.1.9-1
- Add PhyVlab support (courses, assignments, details, attachments, draft upload, finalization, loopback captcha login, and TUI tab).

* Thu Nov 19 2026 BJTU campus contributors - 0.1.8-1
- Use the legacy courseware API session ID when the server supplies one.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.7-1
- Clean up homework, show calendar and grade summaries, and align courseware sessions.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.6-1
- Deduplicate matching course meetings and add a weekly schedule view.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.5-1
- Show classroom occupancy as a weekly grid.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.4-1
- Add room selection and courseware downloads to the TUI.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.3-1
- Add opt-in read-only homework compatibility.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.2-1
- Add a fullscreen campus dashboard.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.1-1
- Add styled terminal tables and show sync failures when a cache is missing.

* Wed Nov 18 2026 BJTU campus contributors - 0.1.0-1
- Initial Linux CLI package.
