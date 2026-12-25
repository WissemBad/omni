//! Machine load for the home page: CPU, memory, and the NVIDIA GPU when `nvidia-smi` is there.
//!
//! The CPU temperature is not exposed by Windows without a hardware driver, so it is reported as absent rather than
//! guessed.

use std::process::Command;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);
static GPU: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

/// (idle, total) processor time since the machine started, in any unit.
#[cfg(windows)]
fn times() -> Option<(u64, u64)> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;
    let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: three output structures that outlive the call.
    unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).ok()? };
    let f = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Some((f(i), f(k) + f(u))) // kernel time includes idle time
}

#[cfg(not(windows))]
fn times() -> Option<(u64, u64)> {
    let t = std::fs::read_to_string("/proc/stat").ok()?;
    let v: Vec<u64> = t
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    Some((*v.get(3)?, v.iter().sum()))
}

/// Percent of the CPU busy since the previous call.
fn cpu_load() -> f64 {
    let first = LAST.lock().is_none();
    if first {
        *LAST.lock() = times();
        std::thread::sleep(Duration::from_millis(200));
    }
    let (Some(now), mut last) = (times(), LAST.lock()) else {
        return 0.0;
    };
    let prev = last.replace(now).unwrap_or(now);
    let total = now.1.saturating_sub(prev.1);
    if total == 0 {
        return 0.0;
    }
    let idle = now.0.saturating_sub(prev.0) as f64 / total as f64;
    round1((100.0 * (1.0 - idle)).max(0.0))
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(windows)]
fn memory() -> Value {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut s = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure announces its size and outlives the call.
    let _ = unsafe { GlobalMemoryStatusEx(&mut s) };
    json!({"total": s.ullTotalPhys, "used": s.ullTotalPhys - s.ullAvailPhys, "percent": s.dwMemoryLoad})
}

#[cfg(not(windows))]
fn memory() -> Value {
    let t = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |k: &str| {
        t.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let (total, free) = (get("MemTotal:"), get("MemAvailable:"));
    let used = total.saturating_sub(free);
    json!({"total": total, "used": used, "percent": (used * 100).checked_div(total).unwrap_or(0)})
}

/// Name, load, temperature, memory and power of the first NVIDIA GPU (cached one second), null without one.
fn gpu() -> Value {
    let mut c = GPU.lock();
    if let Some((at, v)) = c.as_ref() {
        if at.elapsed() < Duration::from_secs(1) {
            return v.clone();
        }
    }
    let v = read_gpu().unwrap_or(Value::Null);
    *c = Some((Instant::now(), v.clone()));
    v
}

fn read_gpu() -> Option<Value> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=name,utilization.gpu,temperature.gpu,memory.used,memory.total,power.draw",
        "--format=csv,noheader,nounits",
    ]);
    let o = crate::windows::quiet(&mut cmd).output().ok()?;
    parse_gpu(String::from_utf8_lossy(&o.stdout).lines().next()?)
}

fn parse_gpu(line: &str) -> Option<Value> {
    let v: Vec<&str> = line.split(',').map(str::trim).collect();
    let [name, load, temp, used, total, power] = v[..] else {
        return None;
    };
    let n = |x: &str| x.parse::<f64>().ok().filter(|v| v.is_finite());
    Some(
        json!({"name": name, "load": n(load), "temp": n(temp), "mem_used": n(used), "mem_total": n(total),
                "power": n(power)}),
    )
}

pub fn sample() -> Value {
    json!({"t": crate::files::now(), "cpu": cpu_load(), "memory": memory(), "gpu": gpu(), "cpu_temp": null})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_has_plausible_values() {
        let s = sample();
        assert!((0.0..=100.0).contains(&s["cpu"].as_f64().unwrap()));
        assert!(s["memory"]["total"].as_u64().unwrap() > 0);
    }

    #[test]
    fn gpu_line() {
        let v = parse_gpu("NVIDIA X, 12, 40, 1000, 8000, [N/A]").unwrap();
        assert_eq!((v["load"].as_f64(), v["power"].is_null()), (Some(12.0), true));
        assert!(parse_gpu("no devices were found").is_none());
    }
}
