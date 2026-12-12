//! `simee create --install` and `--boot` (#2374): the CLI side of `create`'s `install`, `confirm`
//! and `boot` parameters. Android's install is the API's (`create {install}` answers
//! `needs_confirmation` with what it would fetch; this asks once and repeats with `confirm`). An
//! iOS simulator has no such parameter: a runtime comes from `tooling setup`, so a create that
//! fails for want of one runs that setup (its own plan and one yes) and tries once more.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

use crate::license_cli as license;
use crate::tooling_cli::{self, Ask, SetupArgs, ToolingCmd};

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

/// What `create` was asked to do beyond making the device.
pub struct Extras {
    pub install: bool,
    pub yes: bool,
    /// `--accept-android-sdk-license`.
    pub accept_license: bool,
}

/// The simulator OS `runtime` or `device_type` names (`tvOS 26`, `Apple TV 4K`): the OS to download.
pub fn os_to_download(runtime: Option<&str>, device_type: Option<&str>) -> &'static str {
    const OSES: [&str; 4] = ["tvOS", "watchOS", "visionOS", "iOS"];
    let lower = |s: &str| s.to_ascii_lowercase();
    if let Some(r) = runtime.map(lower)
        && let Some(os) = OSES.iter().find(|o| r.contains(&lower(o)))
    {
        return os;
    }
    let d = device_type.map(lower).unwrap_or_default();
    if d.contains("apple tv") {
        "tvOS"
    } else if d.contains("watch") {
        "watchOS"
    } else if d.contains("vision") {
        "visionOS"
    } else {
        "iOS"
    }
}

/// Whether a create failure is the want of a simulator runtime (the one `setup` can fix).
fn lacks_runtime(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("runtime") && (e.contains("no ") || e.contains("not installed") || e.contains("isn't installed"))
}

/// `create`, installing what is missing first when asked. Returns the create's reply.
pub fn create(mut params: Value, extras: Extras, call: Call, err: &mut dyn Write, ask: Ask) -> Result<Value> {
    let Extras { install, yes, accept_license } = extras;
    if !install {
        return call("create", params);
    }
    let android = params["platform"] == "android" || (params["platform"].is_null() && params["system_image"].is_string());
    if android {
        params["install"] = json!(true);
        params["confirm"] = json!(yes);
        license::param(&mut params, accept_license);
        let mut r = call("create", params.clone())?;
        if r["needs_confirmation"] == true {
            let items = r["install"]["results"].as_array().map(Vec::as_slice).unwrap_or_default();
            let lines: Vec<String> = items
                .iter()
                .filter(|i| i["status"] == "needs_confirmation")
                .map(|i| format!("{}: {}", text(&i["id"]), text(&i["would"])))
                .collect();
            confirm(ask, &format!("{}\nInstall it and create the device?", lines.join("\n")))?;
            params["confirm"] = json!(true);
            r = call("create", params.clone())?;
        }
        if r["needs_license"] == true && license::ask_for_create(&r, yes, ask)? {
            params["accept_android_sdk_license"] = json!(true);
            r = call("create", params)?;
        }
        return Ok(r);
    }
    match call("create", params.clone()) {
        Err(e) if lacks_runtime(&e.to_string()) => {
            let os = os_to_download(params["runtime"].as_str(), params["device_type"].as_str());
            writeln!(err, "no {os} runtime to create on: running `tooling setup --runtime {os}`")?;
            let args = SetupArgs { xcode: None, runtimes: vec![os.to_owned()], select: false, plan: false, plan_token: None, json: false };
            // Never answered for the user, `--yes` or not: setup can install Homebrew and Xcode and
            // accept Apple's license, so a person sees its plan and says yes (`tooling setup` has no --yes).
            let mut person = |q: &str| match ask(q)? {
                None => anyhow::bail!(
                    "installing an iOS runtime needs a person's yes to the setup plan above, and there is no terminal to ask on: run \
                     `simee tooling setup --runtime {os}` in one (`--yes` covers Android's system image only), then create again"
                ),
                answer => Ok(answer),
            };
            // The setup prints its plan to stderr: `create`'s stdout is the UDID alone.
            tooling_cli::run(ToolingCmd::Setup(args), call, err, &mut person)?;
            call("create", params)
        }
        other => other,
    }
}

fn confirm(ask: Ask, question: &str) -> Result<()> {
    match ask(question)? {
        Some(true) => Ok(()),
        Some(false) => anyhow::bail!("nothing was installed or created"),
        None => anyhow::bail!("installing needs a person's yes: run it in a terminal, or pass --yes"),
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_create(
        params: Value,
        extras: Extras,
        replies: Vec<Result<Value, String>>,
        answer: Option<bool>,
    ) -> (Result<Value>, Vec<(String, Value)>, Vec<String>) {
        let mut calls = Vec::new();
        let mut asked = Vec::new();
        let mut replies = replies.into_iter();
        let r = create(
            params,
            extras,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                replies.next().expect("a reply").map_err(anyhow::Error::msg)
            },
            &mut Vec::new(),
            &mut |q| {
                asked.push(q.to_owned());
                Ok(answer)
            },
        );
        (r, calls, asked)
    }

    fn needs() -> Value {
        json!({"needs_confirmation": true, "install": {"results": [
            {"id": "system-images;android-36;google_apis;x86_64", "status": "needs_confirmation", "would": "download 1.2 GB"}]}})
    }

    fn android() -> Value {
        json!({"name": "a", "platform": "android", "system_image": "36"})
    }

    #[test]
    fn without_install_the_params_go_through_untouched() {
        let (r, calls, asked) =
            run_create(android(), Extras { install: false, yes: false, accept_license: false }, vec![Ok(json!({"udid": "a"}))], None);
        assert_eq!(r.expect("create")["udid"], "a");
        assert_eq!(calls, [("create".to_owned(), android())]);
        assert!(asked.is_empty());
    }

    #[test]
    fn android_asks_once_then_repeats_with_confirm() {
        let (r, calls, asked) = run_create(
            android(),
            Extras { install: true, yes: false, accept_license: false },
            vec![Ok(needs()), Ok(json!({"udid": "a"}))],
            Some(true),
        );
        assert_eq!(r.expect("create")["udid"], "a");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("download 1.2 GB"), "{asked:?}");
        assert_eq!(calls[0].1["install"], true);
        assert_eq!(calls[0].1["confirm"], false);
        assert_eq!(calls[1].1["confirm"], true);
    }

    #[test]
    fn yes_skips_the_question_and_a_no_creates_nothing() {
        let (r, calls, asked) =
            run_create(android(), Extras { install: true, yes: true, accept_license: false }, vec![Ok(json!({"udid": "a"}))], None);
        assert!(r.is_ok() && asked.is_empty());
        assert_eq!(calls[0].1["confirm"], true);
        let (r, calls, _) =
            run_create(android(), Extras { install: true, yes: false, accept_license: false }, vec![Ok(needs())], Some(false));
        assert!(r.expect_err("declined").to_string().contains("nothing was installed or created"));
        assert_eq!(calls.len(), 1);
        let (r, _, _) = run_create(android(), Extras { install: true, yes: false, accept_license: false }, vec![Ok(needs())], None);
        assert!(r.expect_err("no tty").to_string().contains("--yes"));
    }

    fn ios_missing() -> (Value, Vec<Result<Value, String>>) {
        let ios = json!({"name": "s", "device_type": "Apple TV 4K", "runtime": null, "platform": null, "system_image": null});
        let missing = Err("No tvOS runtimes are installed: `simee tooling setup --runtime tvOS` downloads one".to_owned());
        let plan = Ok(json!({"platform": "ios", "plan_token": "t", "steps": [{"id": "x", "what": "w", "command": "c"}]}));
        let ran = Ok(json!({"results": [{"command": "c", "status": "done"}]}));
        (ios, vec![missing, plan, ran, Ok(json!({"udid": "U"}))])
    }

    #[test]
    fn ios_shows_the_plan_and_asks_a_person_even_with_yes_then_creates_again() {
        let (ios, replies) = ios_missing();
        let (r, calls, asked) = run_create(ios, Extras { install: true, yes: true, accept_license: false }, replies, Some(true));
        assert_eq!(r.expect("create")["udid"], "U");
        assert_eq!(asked.len(), 1, "`--yes` doesn't answer setup's question: {asked:?}");
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(names, ["create", "tooling_setup_plan", "tooling_setup", "create"]);
        assert_eq!(calls[1].1["runtimes"], json!(["tvOS"]));
    }

    #[test]
    fn ios_without_a_terminal_refuses_even_with_yes_and_runs_nothing() {
        let (ios, replies) = ios_missing();
        let (r, calls, _) = run_create(ios, Extras { install: true, yes: true, accept_license: false }, replies, None);
        let e = r.expect_err("no person").to_string();
        assert!(e.contains("simee tooling setup --runtime tvOS"), "{e}");
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(names, ["create", "tooling_setup_plan"], "setup itself never ran");
    }

    fn needs_license() -> Value {
        json!({"needs_license": true, "install": {"results": [{"id": "system-image", "status": "needs_license", "license": {
            "id": "android-sdk-license", "name": "Android Software Development Kit License Agreement",
            "url": "https://developer.android.com/studio/terms"}}]}})
    }

    #[test]
    fn a_license_is_asked_once_then_create_repeats_with_the_acceptance() {
        let (r, calls, asked) = run_create(
            android(),
            Extras { install: true, yes: false, accept_license: false },
            vec![Ok(needs_license()), Ok(json!({"udid": "a"}))],
            Some(true),
        );
        assert_eq!(r.expect("create")["udid"], "a");
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("developer.android.com/studio/terms"), "{asked:?}");
        assert!(
            calls[0].1.get("accept_android_sdk_license").is_none_or(|v| v != true)
                || std::env::var("SIMEE_ACCEPT_ANDROID_SDK_LICENSE").is_ok()
        );
        assert_eq!(calls[1].1["accept_android_sdk_license"], true);
    }

    #[test]
    fn the_flag_goes_with_the_first_call_and_yes_alone_refuses_naming_it() {
        let (r, calls, asked) =
            run_create(android(), Extras { install: true, yes: true, accept_license: true }, vec![Ok(json!({"udid": "a"}))], None);
        assert!(r.is_ok() && asked.is_empty());
        assert_eq!(calls[0].1["accept_android_sdk_license"], true);
        let (r, calls, asked) =
            run_create(android(), Extras { install: true, yes: true, accept_license: false }, vec![Ok(needs_license())], Some(true));
        assert!(r.expect_err("--yes is no acceptance").to_string().contains("--accept-android-sdk-license"));
        assert_eq!((calls.len(), asked.len()), (1, 0));
        let (r, _, _) = run_create(android(), Extras { install: true, yes: false, accept_license: false }, vec![Ok(needs_license())], None);
        assert!(r.expect_err("no terminal").to_string().contains("--accept-android-sdk-license"));
    }

    #[test]
    fn another_ios_failure_is_not_retried() {
        let ios = json!({"name": "s", "device_type": "iPhone 17"});
        let (r, calls, _) =
            run_create(ios, Extras { install: true, yes: true, accept_license: false }, vec![Err("device type not found".into())], None);
        assert!(r.is_err());
        assert_eq!(calls.len(), 1);
    }

    #[test]
    fn the_os_comes_from_the_runtime_then_the_device_type() {
        assert_eq!(os_to_download(Some("watchOS 26"), None), "watchOS");
        assert_eq!(os_to_download(None, Some("Apple Vision Pro")), "visionOS");
        assert_eq!(os_to_download(Some("26.5"), Some("iPhone 17")), "iOS");
    }
}
