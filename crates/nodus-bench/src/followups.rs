//! Benchmark follow-ups: subcommands that live outside `main.rs`'s fixed argument parser.
//!
//! Each subcommand here parses its own flags from the raw argument list, so adding one costs
//! `main.rs` a single dispatch call and none of the shared `Args` struct.
//!
//! - `hyperpath`: split + read-path + oracle checks for the hyper operators ([`crate::hyperpath`]).
//! - `ckpt2`: two-process checkpoint (A builds and saves, B only loads) ([`crate::ckpt2`]).

use std::process::ExitCode;

/// Run a follow-up subcommand if `args` (without `argv[0]`) names one; `None` otherwise.
pub fn dispatch(args: &[String]) -> Option<ExitCode> {
    let rest = &args[args.len().min(1)..];
    let r = match args.first().map(String::as_str)? {
        "hyperpath" => crate::hyperpath::cli(rest),
        "ckpt2" => crate::ckpt2::cli(rest),
        _ => return None,
    };
    Some(match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    })
}

/// Median / min / max of repeated measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stat {
    /// Median (mean of the two middle values for an even count).
    pub med: f64,
    /// Smallest sample.
    pub min: f64,
    /// Largest sample.
    pub max: f64,
    /// Number of samples.
    pub n: usize,
}

impl Stat {
    /// Summarise `xs` (empty gives the all-zero default).
    pub fn of(xs: &[f64]) -> Stat {
        if xs.is_empty() {
            return Stat::default();
        }
        let mut v = xs.to_vec();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = v.len();
        let med = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
        Stat { med, min: v[0], max: v[n - 1], n }
    }

    /// `(max - min) / median`, the relative spread (0 when the median is 0).
    pub fn spread(&self) -> f64 {
        if self.med == 0.0 {
            0.0
        } else {
            (self.max - self.min) / self.med
        }
    }

    /// `{"med":..,"min":..,"max":..,"n":..}`.
    pub fn json(&self) -> String {
        format!("{{\"med\":{:.3},\"min\":{:.3},\"max\":{:.3},\"n\":{}}}", self.med, self.min, self.max, self.n)
    }
}

/// Pull `--flag value` out of `args`, returning the value.
pub fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// Whether the bare switch `name` is present.
pub fn has(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// A flag parsed as `T`, or `default` when absent; an error string when present but bad.
pub fn parse_flag<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> Result<T, String> {
    match flag(args, name) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| format!("bad value for {name}: {v}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_odd_even_empty() {
        assert_eq!(Stat::of(&[]).n, 0);
        let s = Stat::of(&[3.0, 1.0, 2.0]);
        assert_eq!((s.med, s.min, s.max), (2.0, 1.0, 3.0));
        assert_eq!(Stat::of(&[1.0, 2.0, 3.0, 10.0]).med, 2.5);
        assert!((Stat::of(&[1.0, 3.0]).spread() - 1.0).abs() < 1e-12);
    }
}
