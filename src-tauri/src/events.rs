//! Hardware error events from the Windows System log.
//!
//! Windows records it when the CPU or RAM catches itself making a mistake (WHEA) and when the PC
//! blue-screens or loses power. Any of these during a test is proof of instability, even when
//! the test's own math came back right.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HwEvent {
    pub time: String,
    pub id: u32,
    /// "fail" or "warn"
    pub severity: String,
    pub what: String,
}

/// 2026-11-09T14:03:20.000Z
pub fn iso_utc(unix: u64) -> String {
    let (days, s) = ((unix / 86_400) as i64, unix % 86_400);
    // days -> civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", s / 3600, s % 3600 / 60, s % 60)
}

fn classify(provider: &str, id: u32) -> Option<(&'static str, &'static str)> {
    Some(match (provider, id) {
        // Corrected bus errors are usually a device or driver quirk, not the overclock.
        ("Microsoft-Windows-WHEA-Logger", 17) => ("warn", "Corrected PCIe bus error (usually a device or driver, not the tune)"),
        ("Microsoft-Windows-WHEA-Logger", 19) => ("fail", "The processor made an error and corrected it (WHEA 19)"),
        ("Microsoft-Windows-WHEA-Logger", 46 | 47) => ("fail", "Memory error reported by the hardware (WHEA)"),
        ("Microsoft-Windows-WHEA-Logger", 1 | 18 | 20) => ("fail", "Fatal hardware error (WHEA machine check)"),
        ("Microsoft-Windows-WHEA-Logger", _) => ("fail", "Hardware error reported by Windows (WHEA)"),
        ("Microsoft-Windows-Kernel-Power", 41) => ("fail", "The PC restarted without shutting down cleanly"),
        ("Microsoft-Windows-WER-SystemErrorReporting", 1001) => ("fail", "Windows blue-screened"),
        _ => return None,
    })
}

fn attr<'a>(xml: &'a str, tag: &str, name: &str) -> Option<&'a str> {
    let rest = &xml[xml.find(tag)?..];
    let rest = &rest[..rest.find('>')?];
    let rest = &rest[rest.find(name)? + name.len()..];
    let quote = rest.chars().next()?;
    rest[1..].split(quote).next()
}

/// Parses event XML, one or more events in a row.
pub fn parse(xml: &str) -> Vec<HwEvent> {
    xml.split("<Event ")
        .filter_map(|ev| {
            let provider = attr(ev, "<Provider", "Name=")?;
            let after = &ev[ev.find("<EventID")?..];
            let id: u32 = after[after.find('>')? + 1..after.find("</EventID>")?].trim().parse().ok()?;
            let (severity, what) = classify(provider, id)?;
            let time = attr(ev, "<TimeCreated", "SystemTime=").unwrap_or("").to_string();
            Some(HwEvent { time, id, severity: severity.into(), what: what.into() })
        })
        .collect()
}

/// Hardware error events logged since `start_unix`. Empty off Windows or if the log can't be read.
pub fn since(start_unix: u64) -> Vec<HwEvent> {
    #[cfg(windows)]
    {
        let (xml, complete) = read_log("System", start_unix);
        let events = parse(&xml);
        return if complete { events } else { merge(events, parse(&wevtutil("System", start_unix))) };
    }
    #[cfg(not(windows))]
    {
        let _ = start_unix;
        Vec::new()
    }
}

/// Adds the events only the second reader found, oldest first.
#[cfg(windows)]
fn merge(mut events: Vec<HwEvent>, other: Vec<HwEvent>) -> Vec<HwEvent> {
    for ev in other {
        if !events.contains(&ev) {
            events.push(ev);
        }
    }
    events.sort_by(|a, b| a.time.cmp(&b.time));
    events
}

#[cfg(windows)]
fn query(start_unix: u64) -> String {
    format!(
        "*[System[(Provider[@Name='Microsoft-Windows-WHEA-Logger'] or Provider[@Name='Microsoft-Windows-Kernel-Power'] or \
         Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting']) and TimeCreated[@SystemTime>='{}']]]",
        iso_utc(start_unix)
    )
}

/// The same answer from Windows' own tool. Slow while every core is loaded, so it is only the second
/// opinion for when the in-process read could not finish.
#[cfg(windows)]
fn wevtutil(channel: &str, start_unix: u64) -> String {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("wevtutil")
        .args(["qe", channel, &format!("/q:{}", query(start_unix)), "/f:xml", "/c:200"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// One event as XML, or None if Windows can't render it.
#[cfg(windows)]
fn render(event: windows_sys::Win32::System::EventLog::EVT_HANDLE) -> Option<String> {
    use windows_sys::Win32::System::EventLog::{EvtRender, EvtRenderEventXml};
    // The first call only asks for the size, in bytes including the closing zero.
    let (mut bytes, mut props) = (0, 0);
    unsafe { EvtRender(0, event, EvtRenderEventXml, 0, std::ptr::null_mut(), &mut bytes, &mut props) };
    let mut buf = vec![0u16; bytes.div_ceil(2) as usize];
    let ok = unsafe { EvtRender(0, event, EvtRenderEventXml, bytes, buf.as_mut_ptr().cast(), &mut bytes, &mut props) };
    (ok != 0).then(|| String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string())
}

/// XML of the first 200 matching events, oldest first: what `wevtutil qe <channel> /q:... /f:xml /c:200`
/// prints. Asked in-process, because the test loop waits for the answer and starting a program is slow
/// while every core is loaded. False if anything went wrong, so events may be missing.
#[cfg(windows)]
fn read_log(channel: &str, start_unix: u64) -> (String, bool) {
    use windows_sys::Win32::System::EventLog::*;

    struct Handle(EVT_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { EvtClose(self.0) };
        }
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (channel, query) = (wide(channel), wide(&query(start_unix)));
    let (mut xml, mut complete) = (String::new(), true);
    let results = unsafe { EvtQuery(0, channel.as_ptr(), query.as_ptr(), EvtQueryChannelPath | EvtQueryForwardDirection) };
    if results == 0 {
        return (xml, false);
    }
    let results = Handle(results);
    for _ in 0..200 {
        let (mut event, mut got) = (0, 0);
        if unsafe { EvtNext(results.0, 1, &mut event, u32::MAX, 0, &mut got) } == 0 {
            // 259 is ERROR_NO_MORE_ITEMS, the normal end. Anything else stopped the read early.
            complete &= std::io::Error::last_os_error().raw_os_error() == Some(259);
            break;
        }
        let event = Handle(event);
        match render(event.0) {
            Some(ev) => xml.push_str(&ev),
            None => complete = false,
        }
    }
    (xml, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_time() {
        assert_eq!(iso_utc(1_700_000_000), "2023-11-14T22:13:20.000Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn parses_event_xml() {
        let xml = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-WHEA-Logger' Guid='{c26c4f3c-3f66-4e99-8f8a-39405cfed220}'/><EventID>19</EventID><Level>3</Level><TimeCreated SystemTime='2026-11-09T14:03:20.1234567Z'/></System></Event>\
                   <Event xmlns='x'><System><Provider Name='Microsoft-Windows-Kernel-Power' Guid='{1}'/><EventID Qualifiers='0'>41</EventID><TimeCreated SystemTime='2026-11-09T14:05:00.0Z'/></System></Event>\
                   <Event xmlns='x'><System><Provider Name='Microsoft-Windows-Kernel-Power'/><EventID>109</EventID><TimeCreated SystemTime='t'/></System></Event>\
                   <Event xmlns='x'><System><Provider Name=\"Microsoft-Windows-WHEA-Logger\"/><EventID>17</EventID><TimeCreated SystemTime='t'/></System></Event>";
        let ev = parse(xml);
        assert_eq!(ev.len(), 3);
        assert_eq!((ev[0].id, ev[0].severity.as_str(), ev[0].time.as_str()), (19, "fail", "2026-11-09T14:03:20.1234567Z"));
        assert_eq!(ev[1].id, 41);
        assert_eq!(ev[2].severity, "warn");
    }

    /// Both readers must return what Windows' own tool prints for the same question.
    #[cfg(windows)]
    #[test]
    fn reads_the_same_events_as_wevtutil() {
        let query = "/q:*[System[(Provider[@Name='Microsoft-Windows-WHEA-Logger'] or Provider[@Name='Microsoft-Windows-Kernel-Power'] or \
                     Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting']) and TimeCreated[@SystemTime>='1970-01-01T00:00:00.000Z']]]";
        // /uni prints UTF-16, so no letter is changed on the way. Each event is on its own line.
        let plain = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '\u{feff}').collect::<String>();
        for _ in 0..10 {
            let (ours, complete) = read_log("System", 0);
            let out = std::process::Command::new("wevtutil").args(["qe", "System", query, "/f:xml", "/c:200", "/uni:true"]).output().unwrap();
            let fallback = parse(&wevtutil("System", 0));
            if read_log("System", 0).0 != ours {
                continue; // The log changed while we were reading it, so ask everyone again.
            }
            let theirs: Vec<u16> = out.stdout.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            assert!(out.status.success() && complete);
            assert_eq!(plain(&ours), plain(&String::from_utf16_lossy(&theirs)));
            assert_eq!(parse(&ours), fallback);
            assert!(ours.matches("<Event ").count() <= 200);
            return;
        }
        panic!("the System log changed during every one of 10 reads");
    }

    /// No match is a full answer. A log or an event that can't be read is not: it must send us to wevtutil.
    #[cfg(windows)]
    #[test]
    fn a_failed_read_is_not_taken_for_an_empty_log() {
        assert_eq!(read_log("System", 4_000_000_000), (String::new(), true));
        assert_eq!(read_log("No-Such-Log", 0), (String::new(), false));
        assert_eq!(wevtutil("No-Such-Log", 0), "");
        assert_eq!(render(0), None);
    }

    #[cfg(windows)]
    #[test]
    fn merge_keeps_every_event_once_in_time_order() {
        let ev = |time: &str, id| HwEvent { time: time.into(), id, severity: "fail".into(), what: "x".into() };
        let (a, b, c) = (ev("2026-11-09T14:03:20.1Z", 19), ev("2026-11-09T14:03:21.2Z", 18), ev("2026-11-09T14:03:22.3Z", 47));
        let all = vec![a.clone(), b.clone(), c.clone()];
        assert_eq!(merge(vec![a.clone(), c.clone()], all.clone()), all); // one event could not be rendered
        assert_eq!(merge(vec![a.clone(), c.clone()], vec![a.clone(), b.clone()]), all); // wevtutil stopped early too
        assert_eq!(merge(all.clone(), vec![]), all); // wevtutil could not start
        assert_eq!(merge(vec![], all.clone()), all); // the in-process read failed at once
    }
}
