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
        return parse(&read_log("System", start_unix));
    }
    #[cfg(not(windows))]
    {
        let _ = start_unix;
        Vec::new()
    }
}

/// XML of the first 200 matching events, oldest first: what `wevtutil qe <channel> /q:... /f:xml /c:200`
/// prints. Asked in-process, because the test loop waits for the answer and starting a program is slow
/// while every core is loaded.
#[cfg(windows)]
fn read_log(channel: &str, start_unix: u64) -> String {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::EventLog::*;

    struct Handle(EVT_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { EvtClose(self.0) };
        }
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let query = format!(
        "*[System[(Provider[@Name='Microsoft-Windows-WHEA-Logger'] or Provider[@Name='Microsoft-Windows-Kernel-Power'] or \
         Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting']) and TimeCreated[@SystemTime>='{}']]]",
        iso_utc(start_unix)
    );
    let (channel, query) = (wide(channel), wide(&query));
    let mut xml = String::new();
    let results = unsafe { EvtQuery(0, channel.as_ptr(), query.as_ptr(), EvtQueryChannelPath | EvtQueryForwardDirection) };
    if results == 0 {
        return xml;
    }
    let results = Handle(results);
    let mut buf: Vec<u16> = Vec::new();
    for _ in 0..200 {
        let (mut event, mut got) = (0, 0);
        // Fails with "no more items" at the end of the results.
        if unsafe { EvtNext(results.0, 1, &mut event, u32::MAX, 0, &mut got) } == 0 {
            break;
        }
        let event = Handle(event);
        // The first call only asks for the size, in bytes including the closing zero.
        let (mut bytes, mut props) = (0, 0);
        unsafe { EvtRender(0, event.0, EvtRenderEventXml, 0, null_mut(), &mut bytes, &mut props) };
        buf.resize(bytes.div_ceil(2) as usize, 0);
        if unsafe { EvtRender(0, event.0, EvtRenderEventXml, bytes, buf.as_mut_ptr().cast(), &mut bytes, &mut props) } != 0 {
            xml.push_str(String::from_utf16_lossy(&buf).trim_end_matches('\0'));
        }
    }
    xml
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

    /// The in-process reader must return what Windows' own tool prints for the same question.
    #[cfg(windows)]
    #[test]
    fn reads_the_same_events_as_wevtutil() {
        let query = "/q:*[System[(Provider[@Name='Microsoft-Windows-WHEA-Logger'] or Provider[@Name='Microsoft-Windows-Kernel-Power'] or \
                     Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting']) and TimeCreated[@SystemTime>='1970-01-01T00:00:00.000Z']]]";
        let out = std::process::Command::new("wevtutil").args(["qe", "System", query, "/f:xml", "/c:200"]).output().unwrap();
        // wevtutil puts each event on its own line and may re-encode text outside ASCII.
        let plain = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        let ours = read_log("System", 0);
        assert_eq!(plain(&ours), plain(&String::from_utf8_lossy(&out.stdout)));
        assert!(ours.matches("<Event ").count() <= 200);
    }

    #[cfg(windows)]
    #[test]
    fn unreadable_log_or_no_match_is_empty() {
        assert_eq!(read_log("No-Such-Log", 0), "");
        assert_eq!(read_log("System", 4_000_000_000), "");
    }
}
