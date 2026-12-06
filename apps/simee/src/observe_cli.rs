//! `simee observe` and `simee watch` (#2121): the device's whole UI in the observe/watch wire format
//! v1 (docs/observe.md), as JSON lines. `observe` prints one observe frame; `watch` prints the frame
//! the feed starts from and then each diff (or, after a reset, the whole frame again) as it comes,
//! from the `watch` method's cursor long poll, until the feed ends, `--count` frames are out, or
//! Ctrl+C.

use std::io::Write;

use anyhow::{Result, bail};
use serde_json::{Value, json};

/// `simee observe`'s arguments.
#[derive(clap::Args)]
pub struct ObserveArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
}

/// `simee watch`'s arguments.
#[derive(clap::Args)]
pub struct WatchArgs {
    /// A UDID, AVD name, adb serial or `booted`.
    #[arg(default_value = "booted")]
    pub device: String,
    /// Stop after this many frames (the first, whole one included).
    #[arg(long)]
    pub count: Option<u64>,
    /// How long one poll waits for a change, in ms (the method's most is 60000).
    #[arg(long, default_value_t = 30_000)]
    pub wait_ms: u64,
}

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

pub fn observe(a: ObserveArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let frame = call("observe", json!({"device": a.device}))?;
    writeln!(out, "{}", serde_json::to_string(&frame)?)?;
    Ok(())
}

pub fn watch(a: WatchArgs, call: Call<'_>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    if a.count == Some(0) {
        bail!("`--count 0` would print nothing: give 1 or more, or leave it out");
    }
    let mut printed = 0u64;
    let mut params = json!({"device": a.device});
    loop {
        let answer = call("watch", params.clone())?;
        if answer["reset"] == true {
            writeln!(err, "simee watch: the feed started again from a whole frame; replace what you hold with it")?;
        }
        for frame in answer["frames"].as_array().into_iter().flatten() {
            writeln!(out, "{}", serde_json::to_string(frame)?)?;
            printed += 1;
            if a.count.is_some_and(|n| printed >= n) {
                out.flush()?;
                return stop(call, &params, &answer);
            }
        }
        out.flush()?;
        if answer["ended"] == true {
            match answer["error"].as_str() {
                Some(why) => bail!("the watch ended: {why}"),
                None => {
                    writeln!(err, "simee watch: the feed ended")?;
                    return Ok(());
                }
            }
        }
        let Some(cursor) = answer["cursor"].as_str() else { bail!("`watch` answered no cursor: {answer}") };
        params = json!({"device": a.device, "cursor": cursor, "wait_ms": a.wait_ms});
    }
}

/// Ends the feed now, rather than leaving it to its idle end (a server's feed outlives the command).
fn stop(call: Call<'_>, params: &Value, answer: &Value) -> Result<()> {
    if let Some(cursor) = answer["cursor"].as_str() {
        let _ = call("watch", json!({"device": params["device"], "cursor": cursor, "stop": true}));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use clap::Parser;

    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: Sub,
    }

    #[derive(clap::Subcommand)]
    enum Sub {
        Observe(ObserveArgs),
        Watch(WatchArgs),
    }

    struct Script {
        answers: VecDeque<Result<Value, String>>,
        calls: Vec<(String, Value)>,
    }

    impl Script {
        fn new(answers: Vec<Result<Value, String>>) -> Script {
            Script { answers: answers.into(), calls: Vec::new() }
        }

        fn run(&mut self, args: &[&str]) -> Result<(String, String)> {
            let cli = Cli::try_parse_from(std::iter::once("simee").chain(args.iter().copied()))?;
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut call = |method: &str, params: Value| -> Result<Value> {
                self.calls.push((method.to_owned(), params));
                match self.answers.pop_front() {
                    Some(Ok(v)) => Ok(v),
                    Some(Err(e)) => Err(anyhow::anyhow!(e)),
                    None => bail!("no answer scripted for {method}"),
                }
            };
            match cli.cmd {
                Sub::Observe(a) => observe(a, &mut call, &mut out)?,
                Sub::Watch(a) => watch(a, &mut call, &mut out, &mut err)?,
            }
            Ok((String::from_utf8(out)?, String::from_utf8(err)?))
        }
    }

    fn whole(seq: u64) -> Value {
        json!({"wire": 1, "frame": "observe", "seq": seq, "windows": []})
    }

    fn diff(seq: u64) -> Value {
        json!({"wire": 1, "frame": "diff", "seq": seq, "base_seq": seq - 1})
    }

    #[test]
    fn observe_prints_one_frame_as_one_line() {
        let mut s = Script::new(vec![Ok(whole(3))]);
        let (out, _) = s.run(&["observe", "emulator-5554"]).expect("observe");
        assert_eq!(out, format!("{}\n", whole(3)));
        assert_eq!(s.calls, [("observe".to_owned(), json!({"device": "emulator-5554"}))]);
        let mut s = Script::new(vec![Ok(whole(1))]);
        s.run(&["observe"]).expect("observe");
        assert_eq!(s.calls[0].1, json!({"device": "booted"}));
    }

    #[test]
    fn watch_follows_the_cursor_and_prints_each_frame_until_the_feed_ends() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "9:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "9:0", "frames": []})),
            Ok(json!({"cursor": "9:2", "frames": [diff(2), diff(3)]})),
            Ok(json!({"cursor": "9:3", "frames": [whole(8)], "reset": true})),
            Ok(json!({"cursor": "9:3", "frames": [], "ended": true})),
        ]);
        let (out, err) = s.run(&["watch", "pixel", "--wait-ms", "500"]).expect("watch");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        assert_eq!(lines, [whole(1), diff(2), diff(3), whole(8)]);
        assert!(err.contains("started again") && err.contains("feed ended"), "{err}");
        let params: Vec<&Value> = s.calls.iter().map(|(_, p)| p).collect();
        assert_eq!(params[0], &json!({"device": "pixel"}));
        assert_eq!(params[1], &json!({"device": "pixel", "cursor": "9:0", "wait_ms": 500}));
        let cursors: Vec<&str> = params.iter().filter_map(|p| p["cursor"].as_str()).collect();
        assert_eq!(cursors, ["9:0", "9:0", "9:2", "9:3"]);
    }

    #[test]
    fn count_stops_after_that_many_frames_and_stops_the_feed() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:2", "frames": [diff(2), diff(3)]})),
            Ok(json!({"cursor": "4:2", "frames": [], "ended": true})),
        ]);
        let (out, _) = s.run(&["watch", "pixel", "--count", "2"]).expect("watch");
        assert_eq!(out.lines().count(), 2);
        assert_eq!(s.calls.last().expect("a stop").1, json!({"device": "pixel", "cursor": "4:2", "stop": true}));
        assert!(Script::new(vec![]).run(&["watch", "--count", "0"]).is_err());
    }

    #[test]
    fn a_reader_failure_is_an_error_with_its_code() {
        let mut s = Script::new(vec![
            Ok(json!({"cursor": "4:0", "frames": [whole(1)]})),
            Ok(json!({"cursor": "4:0", "frames": [], "ended": true, "error": "extract: the UI server closed the connection"})),
        ]);
        let e = s.run(&["watch", "pixel"]).expect_err("ended with an error").to_string();
        assert!(e.contains("extract: the UI server closed"), "{e}");
        let mut s = Script::new(vec![Err("busy: another UiAutomation client holds it".into())]);
        let e = s.run(&["observe", "pixel"]).expect_err("busy").to_string();
        assert!(e.starts_with("busy: "), "{e}");
    }
}
