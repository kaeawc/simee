//! The CLI side of the Android SDK license check (#3029): the API answers `needs_license` for an
//! item whose license nobody accepted, naming it; this asks a person once and repeats the call with
//! `accept_android_sdk_license`, or refuses naming `--accept-android-sdk-license`.

use anyhow::Result;
use serde_json::{Value, json};

use crate::tooling_cli::Ask;

/// The variable that accepts the license of what a run downloads, read here and again by the API.
const ENV: &str = "SIMEE_ACCEPT_ANDROID_SDK_LICENSE";

/// Whether the environment accepts: `1`, `true` or `yes`.
fn env_accepts() -> bool {
    std::env::var(ENV).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Puts the acceptance in `params` when the flag or the variable gave it (a daemon doesn't see this process's environment).
pub fn param(params: &mut Value, flag: bool) {
    if flag || env_accepts() {
        params["accept_android_sdk_license"] = json!(true);
    }
}

/// The results of `r` (a `tooling_install` reply) that wait for a license.
fn waiting(r: &Value) -> Vec<&Value> {
    r["results"].as_array().into_iter().flatten().filter(|i| i["status"] == "needs_license").collect()
}

/// `name (id): url` of each distinct license `items` wait for.
fn licenses(items: &[&Value]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for i in items {
        let l = &i["license"];
        let line = format!("{} ({}): {}", text(&l["name"]), text(&l["id"]), text(&l["url"]));
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// What a refusal says: the license and the next action.
fn refusal(lines: &[String], why: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "downloading SDK packages needs your acceptance of:\n{}\n{why}: pass --accept-android-sdk-license (or set {ENV}=1) once you have read it",
        lines.join("\n")
    )
}

/// `r` is a reply naming items that wait for a license: asks a person once (never with `--yes`,
/// which is no acceptance, nor with no terminal) and returns whether to repeat the call.
pub fn ask_for(r: &Value, yes: bool, ask: Ask) -> Result<bool> {
    let lines = licenses(&waiting(r));
    ask_lines(&lines, yes, ask)
}

fn ask_lines(lines: &[String], yes: bool, ask: Ask) -> Result<bool> {
    if lines.is_empty() {
        return Ok(false);
    }
    if yes {
        return Err(refusal(lines, "--yes answers the policy's prompt, not the license"));
    }
    let question = format!("Downloading SDK packages needs your acceptance of:\n{}\nAccept the license?", lines.join("\n"));
    match ask(&question)? {
        Some(true) => Ok(true),
        Some(false) => anyhow::bail!("the license was not accepted; nothing was downloaded"),
        None => Err(refusal(lines, "there is no terminal to ask on")),
    }
}

/// A `tooling_install` or `tooling_stage` reply: its items that wait for a license are asked about
/// once, then repeated with `params` plus the acceptance; what the first call did stays in the result.
pub fn accept(
    method: &str,
    mut r: Value,
    params: &mut Value,
    yes: bool,
    call: &mut dyn FnMut(&str, Value) -> Result<Value>,
    ask: Ask,
) -> Result<Value> {
    if !ask_for(&r, yes, ask)? {
        return Ok(r);
    }
    let ids: Vec<Value> = waiting(&r).iter().map(|i| i["id"].clone()).collect();
    let done: Vec<Value> = r["results"].as_array().into_iter().flatten().filter(|i| i["status"] != "needs_license").cloned().collect();
    params["accept_android_sdk_license"] = json!(true);
    params["items"] = json!(ids);
    r = call(method, params.clone())?;
    if let Some(results) = r["results"].as_array_mut() {
        results.splice(0..0, done);
    }
    Ok(r)
}

/// `create --install`'s reply that says the image's license needs accepting: asks, and says whether to repeat the call.
pub fn ask_for_create(r: &Value, yes: bool, ask: Ask) -> Result<bool> {
    ask_for(&r["install"], yes, ask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply() -> Value {
        json!({"needs_license": true, "results": [
            {"id": "platform-tools", "status": "installed"},
            {"id": "system-image", "status": "needs_license", "reason": "x", "license": {
                "id": "android-sdk-license", "name": "Android Software Development Kit License Agreement",
                "url": "https://developer.android.com/studio/terms"}},
            {"id": "simee-renderer", "status": "needs_license", "license": {
                "id": "android-sdk-license", "name": "Android Software Development Kit License Agreement",
                "url": "https://developer.android.com/studio/terms"}}]})
    }

    #[test]
    fn a_person_is_asked_once_for_the_license_both_items_share() {
        let mut asked = Vec::new();
        let mut calls = Vec::new();
        let mut params = json!({"api": "36"});
        let out = accept(
            "tooling_install",
            reply(),
            &mut params,
            false,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(json!({"results": [{"id": "system-image", "status": "installed"}]}))
            },
            &mut |q| {
                asked.push(q.to_owned());
                Ok(Some(true))
            },
        )
        .expect("accepted");
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("Android Software Development Kit License Agreement")
                && asked[0].contains("developer.android.com/studio/terms")
        );
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["accept_android_sdk_license"], true);
        assert_eq!(calls[0].1["items"], json!(["system-image", "simee-renderer"]));
        let statuses: Vec<&str> =
            out["results"].as_array().expect("results").iter().map(|i| i["status"].as_str().expect("status")).collect();
        assert_eq!(statuses, ["installed", "installed"]);
    }

    #[test]
    fn a_stage_repeats_as_a_stage() {
        let mut calls = Vec::new();
        let r = json!({"results": [{"id": "platform-tools", "status": "needs_license", "license": {"id": "android-sdk-license",
            "name": "Android Software Development Kit License Agreement", "url": "https://developer.android.com/studio/terms"}}]});
        accept(
            "tooling_stage",
            r,
            &mut json!({"confirm": true}),
            false,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(json!({"results": []}))
            },
            &mut |_| Ok(Some(true)),
        )
        .expect("accepted");
        assert_eq!(calls[0].0, "tooling_stage");
        assert_eq!(
            (calls[0].1["accept_android_sdk_license"].clone(), calls[0].1["items"].clone()),
            (json!(true), json!(["platform-tools"]))
        );
    }

    #[test]
    fn no_terminal_refuses_naming_the_flag_and_the_license() {
        let e = accept("tooling_install", reply(), &mut json!({}), false, &mut |_, _| panic!("no call"), &mut |_| Ok(None))
            .expect_err("refused")
            .to_string();
        assert!(e.contains("--accept-android-sdk-license") && e.contains("SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1"), "{e}");
        assert!(e.contains("android-sdk-license") && e.contains("https://developer.android.com/studio/terms"), "{e}");
    }

    #[test]
    fn yes_is_no_acceptance_and_never_prompts() {
        let e = accept("tooling_install", reply(), &mut json!({}), true, &mut |_, _| panic!("no call"), &mut |_| panic!("no prompt"))
            .expect_err("refused");
        assert!(e.to_string().contains("--accept-android-sdk-license"), "{e}");
    }

    #[test]
    fn a_no_downloads_nothing() {
        let e = accept("tooling_install", reply(), &mut json!({}), false, &mut |_, _| panic!("no call"), &mut |_| Ok(Some(false)))
            .expect_err("declined");
        assert!(e.to_string().contains("nothing was downloaded"), "{e}");
    }

    #[test]
    fn a_reply_without_a_license_wait_passes_through() {
        let r = json!({"results": [{"id": "platform-tools", "status": "installed"}]});
        let out = accept("tooling_install", r.clone(), &mut json!({}), false, &mut |_, _| panic!("no call"), &mut |_| panic!("no prompt"))
            .expect("through");
        assert_eq!(out, r);
    }

    #[test]
    fn the_flag_goes_into_the_params() {
        let mut p = json!({});
        param(&mut p, true);
        assert_eq!(p["accept_android_sdk_license"], true);
    }
}
