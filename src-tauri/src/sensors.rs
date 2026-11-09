//! Temperatures, clocks, power and fan data, read from the `sensors.exe` helper
//! (LibreHardwareMonitor) that ships next to the app. See sensors/sensors.cs.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Reading {
    /// The PawnIO driver is installed. Without it there is no CPU temperature, power or voltage.
    pub pawnio: bool,
    /// CPU clock comes from the Windows performance counter, not from the CPU itself.
    pub clock_estimated: bool,
    pub cpu_name: Option<String>,
    pub cpu_temp: Option<f32>,
    pub cpu_clock: Option<f32>,
    pub cpu_clock_max: Option<f32>,
    pub cpu_power: Option<f32>,
    pub cpu_vcore: Option<f32>,
    pub cpu_load: Option<f32>,
    pub gpu_name: Option<String>,
    pub gpu_temp: Option<f32>,
    pub gpu_hot: Option<f32>,
    pub gpu_clock: Option<f32>,
    pub gpu_power: Option<f32>,
    pub gpu_fan: Option<f32>,
    pub gpu_load: Option<f32>,
    pub ram: Option<String>,
    pub board: Option<String>,
    pub error: Option<String>,
}

pub struct Sensors {
    latest: Arc<Mutex<Option<(Instant, Reading)>>>,
    child: Mutex<Option<Child>>,
}

impl Sensors {
    /// Starts the helper found in `dir`. If it is missing or fails, readings are simply absent.
    pub fn start(dir: &Path) -> Sensors {
        let latest = Arc::new(Mutex::new(None));
        let mut cmd = Command::new(dir.join("sensors.exe"));
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().ok();
        if let Some(out) = child.as_mut().and_then(|c| c.stdout.take()) {
            let latest = latest.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Ok(r) = serde_json::from_str::<Reading>(&line) {
                        *latest.lock().unwrap() = Some((Instant::now(), r));
                    }
                }
            });
        }
        Sensors { latest, child: Mutex::new(child) }
    }

    /// The newest reading, or None when the helper has been silent for 5 seconds.
    pub fn read(&self) -> Option<Reading> {
        let guard = self.latest.lock().unwrap();
        guard.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(5)).map(|(_, r)| r.clone())
    }
}

impl Drop for Sensors {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_helper_line_with_nulls() {
        let line = r#"{"pawnio":false,"clock_estimated":true,"cpu_name":null,"cpu_temp":null,"cpu_clock":4875.5,"gpu_name":"NVIDIA GeForce RTX 4070","gpu_temp":61,"ram":"2 x 16 GB @ 6000 MHz","error":null}"#;
        let r: Reading = serde_json::from_str(line).unwrap();
        assert_eq!((r.cpu_temp, r.cpu_clock, r.gpu_temp), (None, Some(4875.5), Some(61.0)));
        assert!(r.clock_estimated && !r.pawnio);
    }
}
