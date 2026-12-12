//! `-provision`, `-provision-renderer`, `-provision-dhu`, `-provision-tracing` and `-list-images`: install what simee needs
//! (platform-tools, a system image and the gfxstream renderer) straight from Google's
//! repository, with no Java, sdkmanager or avdmanager.

use anyhow::{Result, bail};
use emu_avd::Env;
use emu_sdk::{Host, Sdk, renderer};

use crate::args::Opts;

/// Whether this host boots guests with the renderer (and so needs it): Apple silicon, and x86_64
/// Linux in software mode. KVM on arm64 Linux boots without one so far.
const BOOTS: bool = cfg!(any(hv_hvf, soft));
/// The ABI this host boots, `None` where it boots none (Windows, Intel Macs): KVM on arm64 Linux
/// boots arm64 guests though it needs no renderer ([`BOOTS`]).
const HOST_ABI: Option<&str> = if cfg!(soft) {
    Some("x86_64")
} else if cfg!(any(hv_hvf, hv_kvm)) {
    Some("arm64-v8a")
} else {
    None
};
const DEFAULT_TAG: &str = "google_apis";
/// The images this host boots: software mode on x86_64 Linux runs x86_64 images only.
const DEFAULT_ABI: &str = if cfg!(soft) { "x86_64" } else { "arm64-v8a" };

/// The SDK to provision: the resolved SDK root, else the platform default; created if missing.
fn sdk(env: &Env, opts: &Opts) -> Result<Sdk> {
    let mut sdk = Sdk::new(env.sdk_or_default())?;
    sdk.refresh = opts.refresh;
    Ok(sdk)
}

/// The license check before a download from Google's repository (#3029): names `d`'s license
/// (title and URL), then accepts it by `-accept-licenses`, `SIMEE_ACCEPT_ANDROID_SDK_LICENSE`, an
/// acceptance remembered for this SDK root, or a yes at a terminal, and otherwise refuses.
fn accept_license(sdk: &Sdk, opts: &Opts, d: &emu_sdk::Download) -> Result<()> {
    let mut terminal = emu_sdk::license::ask_on_terminal();
    let ask = terminal.as_mut().map(|f| f as &mut dyn FnMut(&emu_sdk::license::Terms) -> bool);
    license_gate(sdk.root(), &sdk.terms_of(d), opts.accept_licenses, emu_sdk::license::env_accepts(), ask)
}

/// [`accept_license`] with the host's answers given: the flag, the variable and a person to ask.
fn license_gate(
    root: &std::path::Path,
    terms: &emu_sdk::license::Terms,
    flag: bool,
    env: bool,
    ask: Option<&mut dyn FnMut(&emu_sdk::license::Terms) -> bool>,
) -> Result<()> {
    use emu_sdk::license::{self, Consent, Via};
    let mut consent = Consent { flag, env, how: "-accept-licenses", ask };
    if consent.ask.is_none() && !flag && !env && !license::is_remembered(root, terms) {
        eprintln!("emu: license: {}", terms.line());
    }
    match license::require(root, terms, &mut consent)? {
        Via::Remembered | Via::Asked => {}
        via => println!("license: {} (accepted by {})", terms.line(), via.name()),
    }
    Ok(())
}

/// The channels `-channel` allows: stable alone by default.
fn channels(opts: &Opts) -> &'static [&'static str] {
    opts.channel.as_deref().and_then(emu_sdk::channels_up_to).unwrap_or(&emu_sdk::CHANNELS[..1])
}

/// The command that installs the system image at `sysdir` (`system-images/android-36/google_apis/arm64-v8a`,
/// absolute or relative): api, tag and abi filled in from it. `None` when `sysdir` isn't in that layout.
pub fn provision_command(sysdir: &str) -> Option<String> {
    let parts: Vec<&str> = sysdir.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).take(4).collect();
    let [abi, tag, platform, "system-images"] = parts.as_slice() else { return None };
    let api = platform.strip_prefix("android-").unwrap_or(platform);
    Some(format!("emu -provision {api} -tag {tag} -abi {abi}"))
}

/// The warning `-provision` gives when `abi` isn't the one this host boots (`host_abi`, `None`
/// where it boots none): the image installs, but an AVD made from it fails to boot here (#2366).
fn abi_warning(api: &str, tag: &str, abi: &str, host_abi: Option<&str>) -> Option<String> {
    let host_abi = host_abi.filter(|h| *h != abi)?;
    Some(format!(
        "this host boots {host_abi} images, not {abi}: an AVD made from this image won't boot here (try `emu -provision {api} -tag {tag} -abi {host_abi}`; `emu -list-images -tag {tag} -abi {host_abi}` shows what Google publishes)"
    ))
}

/// Whether `-provision-package name` goes through `install_platform_tools`, not Google's manifest.
fn routes_to_platform_tools(name: &str) -> bool {
    name == emu_sdk::adb::PACKAGE
}

/// `-provision-package`: install one package from the main repository.
pub fn provision_package(env: &Env, name: &str, opts: &Opts) -> Result<()> {
    let sdk = sdk(env, opts)?;
    println!("SDK: {}", sdk.root().display());
    // platform-tools has its own path: simee's pinned adb where Google ships none (arm64 Linux).
    if routes_to_platform_tools(name) {
        return install_platform_tools(&sdk, opts);
    }
    install(&sdk, opts, name, || sdk.manifest(&emu_sdk::repository_url())?.resolve(name, Host::current()))
}

pub fn list_images(env: &Env, opts: &Opts) -> Result<()> {
    let sdk = sdk(env, opts)?;
    let abi = opts.abi.as_deref().unwrap_or(DEFAULT_ABI);
    println!("{:<16} {:<28} {:>5} {:>9}  installed", "api", "tag", "rev", "size");
    let mut n = 0;
    let channels = channels(opts);
    for m in sdk.system_image_manifests(opts.tag.as_deref())? {
        for d in m.system_images_in(Host::current(), opts.tag.as_deref(), abi, channels) {
            let Some(p) = emu_sdk::SysImagePath::parse(&d.path) else { continue };
            let api = p.api();
            let have = if sdk.is_installed(&d.install_dir()) { "yes" } else { "" };
            println!("{api:<16} {:<28} {:>5} {:>9}  {have}", p.tag, d.revision.to_string(), emu_sdk::format_size(d.size));
            n += 1;
        }
    }
    if n == 0 {
        bail!(
            "no {} {abi} system images for {}{}{}",
            channels.last().copied().unwrap_or("stable"),
            Host::current(),
            opts.tag.as_ref().map(|t| format!(" with tag {t}")).unwrap_or_default(),
            if opts.channel.is_none() { " (`-channel beta`, `dev` or `canary` lists preview images)" } else { "" }
        );
    }
    Ok(())
}

pub fn provision(env: &Env, api: &str, opts: &Opts) -> Result<()> {
    let sdk = sdk(env, opts)?;
    let tag = opts.tag.as_deref().unwrap_or(DEFAULT_TAG);
    let abi = opts.abi.as_deref().unwrap_or(DEFAULT_ABI);
    if let Some(warning) = abi_warning(api, tag, abi, HOST_ABI) {
        eprintln!("emu: warning: {warning}");
    }
    // Refuse before a multi-gigabyte download, not after (also under -dry-run, which says so).
    if let Some(profile) = &opts.profile {
        emu_avd::check_profile(profile, tag)?;
    }
    if let Some(name) = &opts.create_avd
        && (env.avd_home.join(format!("{name}.avd")).exists() || env.avd_home.join(format!("{name}.ini")).exists())
    {
        bail!("AVD '{name}' already exists");
    }
    println!("SDK: {}", sdk.root().display());

    install_platform_tools(&sdk, opts)?;
    let mut image = emu_sdk::system_image_path(api, tag, abi);
    if sdk.is_installed(&emu_sdk::install_dir(&image)) {
        println!("have {image}");
    } else {
        let chan = if opts.channel.is_some() { format!(" -channel {}", channels(opts).last().unwrap_or(&"stable")) } else { String::new() };
        let d = match sdk.find_system_image_in(api, tag, abi, Host::current(), channels(opts)) {
            Err(e @ (emu_sdk::Error::UnknownPackage(..) | emu_sdk::Error::Command(..) | emu_sdk::Error::NoArchive(..))) => {
                let more = if opts.channel.is_none() { "; `-channel beta`, `dev` or `canary` reaches preview images" } else { "" };
                bail!("{e} (`emu -list-images -tag {tag}{chan}` shows what is available{more})")
            }
            r => r?,
        };
        if d.path != image {
            println!("{image} isn't published; {} is", d.path);
        }
        image.clone_from(&d.path);
        install(&sdk, opts, &image, || Ok(d))?;
    }
    if !opts.no_renderer {
        if BOOTS {
            renderer(&sdk, opts, opts.provision_renderer)?;
        } else {
            println!(
                "skipping the renderer: emu renders guests only on Apple silicon and x86_64 Linux (-provision-renderer installs it anyway)"
            );
        }
    }

    if let Some(name) = &opts.create_avd {
        let sysdir = emu_sdk::install_dir(&image).to_string_lossy().into_owned();
        if opts.dry_run {
            println!("would create AVD {name} from {sysdir}");
        } else {
            let env = Env { sdk_root: Some(sdk.root().to_path_buf()), ..env.clone() };
            crate::create_avd(&env, name, &sysdir, opts)?;
        }
    }
    Ok(())
}

/// Installs platform-tools: Google's archive where it has one for this host, else on arm64 Linux
/// simee's own pinned `adb` build (`emu_sdk::adb`, SHA-256 checked). A host with neither gets a
/// note, not an error: installing nothing beats an `adb` that can't run here.
fn install_platform_tools(sdk: &Sdk, opts: &Opts) -> Result<()> {
    let host = Host::current();
    let pin = emu_sdk::adb::pin()?;
    let resolve = || emu_sdk::adb::resolve(&sdk.manifest(&emu_sdk::repository_url())?, host, pin.as_ref(), &emu_sdk::adb::base_url());
    let dir = emu_sdk::install_dir(emu_sdk::adb::PACKAGE);
    if sdk.is_installed(&dir) {
        println!("have platform-tools");
        return Ok(());
    }
    match resolve() {
        Ok(d) if emu_sdk::adb::builds_for(host) && pin.as_ref().is_some_and(|p| d.url.ends_with(&p.asset)) => {
            let pin = pin.as_ref().expect("checked above");
            if opts.dry_run {
                println!("platform-tools r{} (simee's build: Google ships no adb for {host})", d.revision);
                println!("  url    {}", d.url);
                println!("  size   {} ({})", d.size, emu_sdk::format_size(d.size));
                println!("  sha256 {}", pin.sha256);
                println!("  into   {}", sdk.root().join(&dir).display());
                return Ok(());
            }
            println!("installing platform-tools r{} (simee's build: Google ships no adb for {host})", d.revision);
            let dest = sdk.install_adb(&d, pin)?;
            println!("installed platform-tools r{} at {}", d.revision, dest.display());
            Ok(())
        }
        Ok(d) => install(sdk, opts, emu_sdk::adb::PACKAGE, || Ok(d)),
        // Google publishes no platform-tools for this host (its linux archive is x86_64 only) and
        // simee has no build of its own for it.
        Err(emu_sdk::Error::NoArchive(..)) => {
            println!(
                "skipping platform-tools: Google publishes no adb for {host}{}; install your distro's adb package (android-tools-adb) and emu uses the one on the PATH",
                if emu_sdk::adb::builds_for(host) { " and simee's own build isn't published yet" } else { "" }
            );
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// Installs package `path` unless the SDK has it; `resolve` finds its download. With `-dry-run`,
/// prints what would be downloaded instead.
fn install(sdk: &Sdk, opts: &Opts, path: &str, resolve: impl FnOnce() -> emu_sdk::Result<emu_sdk::Download>) -> Result<()> {
    let dir = emu_sdk::install_dir(path);
    if sdk.is_installed(&dir) {
        println!("have {path}");
        return Ok(());
    }
    let d = resolve()?;
    if opts.dry_run {
        println!("{path} r{}", d.revision);
        println!("  url  {}", d.url);
        println!("  size {} ({})", d.size, emu_sdk::format_size(d.size));
        println!("  sha1 {}", d.sha1);
        println!("  into {}", sdk.root().join(&dir).display());
        return Ok(());
    }
    accept_license(sdk, opts, &d)?;
    println!("installing {path} r{}", d.revision);
    let dest = sdk.install(&d)?;
    println!("installed {path} r{} at {}", d.revision, dest.display());
    Ok(())
}

/// `-provision-renderer`: install (or update to) the newest renderer.
pub fn provision_renderer(env: &Env, opts: &Opts) -> Result<()> {
    let sdk = sdk(env, opts)?;
    println!("SDK: {}", sdk.root().display());
    renderer(&sdk, opts, true)
}

/// The installed renderer at `revision`, only when `current` points at it: a kept copy that isn't
/// current isn't the one emu loads, so it doesn't count as "have".
fn installed_and_current(
    installed: &[renderer::Installed],
    current: Option<emu_sdk::Revision>,
    revision: emu_sdk::Revision,
) -> Option<&renderer::Installed> {
    installed.iter().find(|i| i.marker.revision == revision && current == Some(revision))
}

/// Installs the gfxstream renderer out of the `emulator` package (see [`install_renderer`]),
/// then, unless it's a dry run, initializes it once so the first boot finds Metal's shader
/// cache warm ([`warm_renderer`]).
fn renderer(sdk: &Sdk, opts: &Opts, update: bool) -> Result<()> {
    install_renderer(sdk, opts, update)?;
    if !opts.dry_run {
        warm_renderer(sdk.root());
    }
    Ok(())
}

/// Initializes the renderer boots will use once, in a child process: its init compiles ANGLE's
/// Metal shader library (about 4 s), which then sits in emu's own shader cache, so the first
/// boot doesn't wait for it.
#[cfg(hv_hvf)]
fn warm_renderer(root: &std::path::Path) {
    let Some(lib64) = renderer::find_lib64(root) else { return };
    let (ok, warmed, took) = crate::vkprobe::warm(&lib64);
    if !ok {
        println!("renderer probed in {:.1} s; MoltenVK didn't come up, so boots use lavapipe (software Vulkan)", took.as_secs_f64());
    } else if warmed {
        println!("renderer initialized in {:.1} s, its Metal shaders now cached", took.as_secs_f64());
    } else {
        eprintln!("emu: warming the renderer failed after {:.1} s; the first boot compiles its shaders instead", took.as_secs_f64());
    }
}

#[cfg(not(hv_hvf))]
fn warm_renderer(_: &std::path::Path) {}

/// Installs the gfxstream renderer out of the `emulator` package. With `update` the newest
/// stable revision is installed unless it already is; without it (plain `-provision`) any
/// renderer the SDK already has will do, including the SDK's own emulator package.
fn install_renderer(sdk: &Sdk, opts: &Opts, update: bool) -> Result<()> {
    let root = sdk.root();
    let chosen = renderer::choose_lenient(root);
    let installed = renderer::installed(root);
    let existing = chosen.as_ref().map(|c| c.lib64.clone());
    if let Some(why) = renderer::sdk_arch_mismatch(root) {
        println!("note: skipped renderer: {why}");
    }
    if !update
        && !opts.dry_run
        && let Some(lib64) = &existing
    {
        let why = chosen.as_ref().map(|c| format!(": {}", c.reason)).unwrap_or_default();
        println!("have renderer ({}{why})", lib64.display());
        return Ok(());
    }
    let d = sdk.manifest(&emu_sdk::repository_url())?.resolve(renderer::PACKAGE, renderer::host())?;
    let have = installed_and_current(&installed, renderer::current_revision(root), d.revision);
    if opts.dry_run {
        let state = match (have, &existing) {
            (Some(_), _) => " (installed)".to_string(),
            (None, Some(lib64)) if !update => format!(" (not needed: have {})", lib64.display()),
            _ => String::new(),
        };
        println!("renderer: {} r{}{state}", renderer::PACKAGE, d.revision);
        println!("  url  {}", d.url);
        println!("  size {} ({})", d.size, emu_sdk::format_size(d.size));
        println!("  sha1 {}", d.sha1);
        println!("  only {} (not {})", renderer::INCLUDE.join(" "), renderer::EXCLUDE.join(" "));
        println!("  into {}", renderer::dir(root, d.revision).join("lib64").display());
        return Ok(());
    }
    if let Some(i) = have {
        println!("have renderer r{} ({})", d.revision, i.lib64().display());
        return Ok(());
    }
    accept_license(sdk, opts, &d)?;
    println!("installing renderer r{} (lib64 of the {} package)", d.revision, renderer::PACKAGE);
    // Asked again under the renderer's lock: a concurrent install may have finished meanwhile.
    let present = || installed_and_current(&renderer::installed(root), renderer::current_revision(root), d.revision).is_some();
    let Some(inst) = sdk.install_renderer_new(&d, present)? else {
        println!("have renderer r{} (installed by another run)", d.revision);
        return Ok(());
    };
    println!(
        "installed renderer r{} at {} ({} on disk, from a {} archive)",
        d.revision,
        inst.lib64().display(),
        emu_sdk::format_size(renderer::disk_usage(&inst.dir)),
        emu_sdk::format_size(d.size)
    );
    if let Some(c) = renderer::choose_lenient(root) {
        println!("emu will use {} ({})", c.lib64.display(), c.reason);
    }
    Ok(())
}

/// `-provision-dhu`: install Google's Android Auto Desktop Head Unit on request. Reuses an
/// install already in `<sdk>/extras/google/auto` (Android Studio's SDK Manager puts it there)
/// when it is the requested revision and channel, and installs over it otherwise (an upgrade,
/// or `-dhu-beta`). Never installs without `-accept-licenses`; `-dry-run` shows what would be
/// fetched and under which license, and needs no acceptance.
pub fn provision_dhu(env: &Env, opts: &Opts) -> Result<()> {
    use emu_sdk::dhu;
    let sdk = sdk(env, opts)?;
    println!("SDK: {}", sdk.root().display());
    let channel = if opts.dhu_beta { dhu::Channel::Beta } else { dhu::Channel::Stable };
    let plan = dhu::resolve(&sdk.manifest(&emu_sdk::repository_url())?, Host::current(), channel)?;
    install_dhu(&sdk, &plan, opts)
}

/// `-provision-tracing VERSION`: fetch `libtracing_perfetto.so` on request, from Google's Maven,
/// checked against the version's pinned size and SHA-256. `-dry-run` prints what would be fetched.
pub fn provision_tracing(env: &Env, version: &str, opts: &Opts) -> Result<()> {
    use emu_sdk::tracing;
    let plan = tracing::resolve(version, &tracing::maven_base())?;
    let sdk = sdk(env, opts)?;
    println!("SDK: {}", sdk.root().display());
    let into = tracing::dir(sdk.root(), version);
    if opts.dry_run {
        println!("libtracing_perfetto.so {version}");
        println!("  url    {}", plan.url);
        println!("  size   {} ({})", plan.pin.size, emu_sdk::format_size(plan.pin.size));
        println!("  sha256 {}", plan.pin.sha256);
        println!("  into   {}", into.display());
        return Ok(());
    }
    if tracing::installed(sdk.root(), version) {
        println!("have libtracing_perfetto.so {version} ({})", into.display());
        return Ok(());
    }
    println!("installing libtracing_perfetto.so {version} ({})", emu_sdk::format_size(plan.pin.size));
    let dest = sdk.install_tracing_perfetto(&plan)?;
    println!("installed libtracing_perfetto.so {version} at {}", dest.display());
    Ok(())
}

/// The license ids the user accepted on the command line or in the environment
/// (`SIMEE_ACCEPT_ANDROID_SDK_LICENSE`): `-accept-licenses` accepts the Android SDK license, which is what the refusal message names.
fn accepted_licenses(opts: &Opts) -> Vec<&'static str> {
    if opts.accept_licenses || emu_sdk::license::env_accepts() { vec![emu_sdk::dhu::SDK_LICENSE] } else { Vec::new() }
}

/// The "have" line for an installed DHU: the revision on disk, which may be newer than the plan's.
fn dhu_have_line(root: &std::path::Path) -> String {
    use emu_sdk::dhu;
    let exe = dhu::executable(root).unwrap_or_else(|| dhu::dir(root));
    match dhu::installed(root).and_then(|i| i.revision) {
        Some(r) => format!("have {} r{r} ({})", dhu::PACKAGE, exe.display()),
        None => format!("have {} ({})", dhu::PACKAGE, exe.display()),
    }
}

fn install_dhu(sdk: &Sdk, plan: &emu_sdk::dhu::Plan, opts: &Opts) -> Result<()> {
    use emu_sdk::dhu;
    let d = &plan.download;
    if opts.dry_run {
        println!("{} r{}", dhu::PACKAGE, d.revision);
        println!("  url     {}", d.url);
        println!("  size    {} ({})", d.size, emu_sdk::format_size(d.size));
        println!("  sha1    {}", d.sha1);
        println!("  license {}", plan.license.as_ref().map_or("none", |l| l.id.as_str()));
        println!("  into    {}", dhu::dir(sdk.root()).display());
        return Ok(());
    }
    if plan.is_installed(sdk.root()) {
        println!("{}", dhu_have_line(sdk.root()));
        return Ok(());
    }
    if accepted_licenses(opts).is_empty() {
        bail!(
            "{} is under the Android SDK license '{}', which doesn't allow redistribution, so simee fetches it from \
             Google only when you accept it: read the terms at https://developer.android.com/studio/terms and rerun with -accept-licenses (or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1)",
            dhu::PACKAGE,
            plan.license.as_ref().map_or(dhu::SDK_LICENSE, |l| l.id.as_str())
        );
    }
    println!("installing {} r{} ({})", dhu::PACKAGE, d.revision, emu_sdk::format_size(d.size));
    match sdk.install_dhu(plan, &accepted_licenses(opts)) {
        Ok(dest) => {
            println!("installed {} r{} at {}", dhu::PACKAGE, d.revision, dest.display());
            Ok(())
        }
        Err(emu_sdk::Error::License(id)) => bail!(
            "{} is under the Android SDK license '{id}', which doesn't allow redistribution, so simee fetches it from \
             Google only when you accept it: read the terms at https://developer.android.com/studio/terms and rerun with -accept-licenses (or set SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1)",
            dhu::PACKAGE
        ),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_fix_for_a_missing_image_fills_in_api_tag_and_abi() {
        assert_eq!(
            super::provision_command("system-images/android-36.1/google_apis_playstore/arm64-v8a").as_deref(),
            Some("emu -provision 36.1 -tag google_apis_playstore -abi arm64-v8a")
        );
        assert_eq!(
            super::provision_command("/sdk/system-images/android-34/default/x86_64/").as_deref(),
            Some("emu -provision 34 -tag default -abi x86_64")
        );
        assert_eq!(super::provision_command("/somewhere/else"), None);
    }

    #[test]
    fn provisioning_another_hosts_abi_warns_with_the_one_that_boots() {
        let w = super::abi_warning("36", "google_apis", "x86_64", Some("arm64-v8a")).expect("mismatch warns");
        assert!(w.contains("boots arm64-v8a images, not x86_64"), "{w}");
        assert!(w.contains("`emu -provision 36 -tag google_apis -abi arm64-v8a`"), "{w}");
        assert_eq!(super::abi_warning("36", "google_apis", "arm64-v8a", Some("arm64-v8a")), None);
        assert_eq!(super::abi_warning("36", "google_apis", "x86_64", None), None, "a host that boots nothing: no warning");
    }

    #[test]
    fn host_abi_is_what_this_host_boots() {
        let want = if cfg!(soft) {
            Some("x86_64")
        } else if cfg!(any(hv_hvf, hv_kvm)) {
            Some("arm64-v8a")
        } else {
            None
        };
        assert_eq!(super::HOST_ABI, want);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!(super::HOST_ABI, Some("arm64-v8a"), "arm64 Linux boots arm64 guests under KVM");
    }

    use super::*;
    use std::path::PathBuf;

    #[test]
    fn platform_tools_takes_the_adb_path_and_other_packages_do_not() {
        assert!(routes_to_platform_tools("platform-tools"));
        assert!(!routes_to_platform_tools("build-tools;36.0.0"));
        assert!(!routes_to_platform_tools("platforms;android-36"));
    }

    #[test]
    fn a_kept_renderer_that_is_not_current_is_not_had() {
        let rev = |s: &str| s.parse::<emu_sdk::Revision>().expect("revision");
        let marker = |s: &str| renderer::Marker { revision: rev(s), sha1: String::new(), url: String::new() };
        let installed = vec![
            renderer::Installed { dir: PathBuf::from("/r/37.3.11"), marker: marker("37.3.11") },
            renderer::Installed { dir: PathBuf::from("/r/37.3.10"), marker: marker("37.3.10") },
        ];
        let want = rev("37.3.10");
        assert!(installed_and_current(&installed, Some(rev("37.3.11")), want).is_none());
        assert!(installed_and_current(&installed, None, want).is_none());
        assert!(installed_and_current(&installed, Some(want), want).is_some());
    }

    fn opts(line: &str) -> Opts {
        crate::args::parse(line.split(' ').map(String::from)).expect("parse")
    }

    #[test]
    fn provision_tracing_names_a_pinned_version_and_never_fetches_on_a_dry_run() {
        let root = std::env::temp_dir().join(format!("emu-provision-tracing-{}", std::process::id()));
        let env = Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        provision_tracing(&env, "1.0.1", &opts("-provision-tracing 1.0.1 -dry-run")).expect("dry run");
        assert!(!root.join("sdk/simee/tracing-perfetto").exists());
        let e = provision_tracing(&env, "9.9.9", &opts("-provision-tracing 9.9.9")).expect_err("unpinned").to_string();
        assert!(e.contains("isn't one simee fetches") && e.contains("1.0.0, 1.0.1"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_profile_the_tag_refuses_is_refused_before_anything_is_fetched() {
        let root = std::env::temp_dir().join(format!("emu-provision-profile-{}", std::process::id()));
        let env = Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        for dry in ["", " -dry-run"] {
            let line = format!("-provision 34 -tag android-tv -create-avd tv -profile software-lite{dry}");
            let err = provision(&env, "34", &opts(&line)).expect_err("a TV has no screen to shrink").to_string();
            assert!(err.contains("software-lite") && err.contains("android-tv"), "{err}");
        }
        // No manifest was fetched and nothing was installed: the SDK directory has no files.
        let files = |d: &std::path::Path| std::fs::read_dir(d).map(|r| r.count()).unwrap_or(0);
        assert_eq!(files(&root.join("sdk")), 0, "nothing under the SDK");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A DHU plan served from a local file, under `license`.
    fn dhu_plan(work: &std::path::Path, license: &str) -> emu_sdk::dhu::Plan {
        use emu_sdk::{Download, License, Revision, dhu, sha1_hex, testing::stored_zip};
        let zip = stored_zip(&[("auto/desktop-head-unit", b"#!/bin/sh\n")]);
        let file = work.join("dhu.zip");
        std::fs::write(&file, &zip).expect("zip");
        emu_sdk::dhu::Plan {
            download: Download {
                path: dhu::PACKAGE.into(),
                revision: Revision { major: 2, ..Revision::default() },
                api_level: None,
                tags: Vec::new(),
                channel: "stable".into(),
                url: format!("file://{}", file.display()),
                size: zip.len() as u64,
                sha1: sha1_hex(&zip),
            },
            channel: dhu::Channel::Stable,
            license: Some(License { id: license.into(), text: String::new() }),
        }
    }

    fn dhu_sandbox(name: &str) -> (PathBuf, Sdk) {
        let work = std::env::temp_dir().join(format!("emu-provision-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).expect("work");
        let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
        sdk.quiet = true;
        (work, sdk)
    }

    #[test]
    fn the_dhu_is_not_installed_without_accepting_the_license() {
        let (work, sdk) = dhu_sandbox("dhu-refuse");
        let plan = dhu_plan(&work, "android-sdk-license");
        let err = install_dhu(&sdk, &plan, &opts("-provision-dhu")).expect_err("refused").to_string();
        assert!(err.contains("-accept-licenses") && err.contains("android-sdk-license"), "{err}");
        assert!(emu_sdk::dhu::executable(sdk.root()).is_none() && !sdk.downloads().exists(), "refused before any download");
        // -dry-run needs no acceptance and installs nothing.
        install_dhu(&sdk, &plan, &opts("-provision-dhu -dry-run")).expect("dry run");
        assert!(emu_sdk::dhu::executable(sdk.root()).is_none());
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn accepting_the_android_sdk_license_installs_the_dhu_and_a_second_run_keeps_it() {
        // curl fetches the archive and unzip unpacks it.
        if !emu_sdk::testing::have_tools("accepting_the_android_sdk_license_installs_the_dhu_and_a_second_run_keeps_it", &["curl", "unzip"])
        {
            return;
        }
        let (work, sdk) = dhu_sandbox("dhu-accept");
        let plan = dhu_plan(&work, "android-sdk-license");
        install_dhu(&sdk, &plan, &opts("-provision-dhu -accept-licenses")).expect("installed");
        assert!(plan.is_installed(sdk.root()));
        // Gone from the archive's source: a second run must not fetch it again.
        std::fs::remove_file(work.join("dhu.zip")).expect("rm");
        install_dhu(&sdk, &plan, &opts("-provision-dhu")).expect("already installed, no acceptance needed");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn accepting_does_not_accept_a_license_other_than_the_one_named() {
        let (work, sdk) = dhu_sandbox("dhu-other");
        let plan = dhu_plan(&work, "some-other-license");
        let err = install_dhu(&sdk, &plan, &opts("-provision-dhu -accept-licenses")).expect_err("not the named license");
        assert!(err.to_string().contains("some-other-license"), "{err}");
        assert!(emu_sdk::dhu::executable(sdk.root()).is_none());
        let _ = std::fs::remove_dir_all(work);
    }

    fn root(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("emu-provision-license-{name}"))
    }

    #[test]
    fn a_download_without_acceptance_is_refused_naming_the_flag_and_the_license() {
        let dir = root("refuse");
        let err = license_gate(&dir, &emu_sdk::license::Terms::android_sdk(), false, false, None).expect_err("refused").to_string();
        assert!(err.contains("-accept-licenses") && err.contains("SIMEE_ACCEPT_ANDROID_SDK_LICENSE"), "{err}");
        assert!(err.contains("developer.android.com/studio/terms"), "{err}");
    }

    #[test]
    fn the_flag_the_variable_and_a_person_each_accept_and_a_second_run_is_not_asked() {
        let terms = emu_sdk::license::Terms::android_sdk();
        for (flag, env) in [(true, false), (false, true)] {
            let dir = root("accept");
            license_gate(&dir, &terms, flag, env, None).expect("accepted");
            license_gate(&dir, &terms, false, false, None).expect("remembered");
        }
        let dir = root("asked");
        let mut asked = 0;
        let mut yes = |_: &emu_sdk::license::Terms| {
            asked += 1;
            true
        };
        license_gate(&dir, &terms, false, false, Some(&mut yes)).expect("asked");
        license_gate(&dir, &terms, false, false, None).expect("remembered");
        assert_eq!(asked, 1);
        let dir = root("no");
        let mut no = |_: &emu_sdk::license::Terms| false;
        assert!(license_gate(&dir, &terms, false, false, Some(&mut no)).is_err());
    }

    #[test]
    fn a_preview_package_names_its_own_license() {
        let dir = root("preview");
        license_gate(&dir, &emu_sdk::license::Terms::android_sdk(), true, false, None).expect("sdk license");
        let preview = emu_sdk::license::Terms {
            id: "android-sdk-preview-license".into(),
            name: "Android SDK Preview License".into(),
            url: "https://dl.google.com/android/repository/sys-img/google_apis/sys-img2-3.xml".into(),
            hash: None,
        };
        let err = license_gate(&dir, &preview, false, false, None).expect_err("another license").to_string();
        assert!(err.contains("android-sdk-preview-license") && err.contains("Android SDK Preview License"), "{err}");
    }

    #[test]
    fn an_install_stops_at_the_license_before_any_download() {
        let (work, mut sdk) = dhu_sandbox("install-refuse");
        // The manifest comes from the cache, offline: the license is read from it, nothing is fetched.
        sdk.offline = true;
        std::fs::create_dir_all(sdk.downloads()).expect("downloads");
        let manifest = include_str!("../../../crates/emu-sdk/testdata/repository2-3.xml");
        std::fs::write(sdk.cache_path(&emu_sdk::repository_url()), manifest).expect("cache");
        let d = emu_sdk::Download {
            path: "platform-tools".into(),
            revision: emu_sdk::Revision { major: 1, ..emu_sdk::Revision::default() },
            api_level: None,
            tags: Vec::new(),
            channel: "stable".into(),
            url: "file:///nonexistent.zip".into(),
            size: 1,
            sha1: "0".repeat(40),
        };
        // No terminal under a test, so nobody to ask.
        let err = install(&sdk, &opts("-provision-package platform-tools"), "platform-tools", || Ok(d)).expect_err("refused");
        assert!(err.to_string().contains("-accept-licenses"), "{err}");
        let fetched: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("dir").flatten().map(|e| e.file_name()).collect();
        assert_eq!(fetched.len(), 1, "only the cached manifest, no archive: {fetched:?}");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_newer_dhu_on_disk_is_reported_with_its_own_revision_and_nothing_is_fetched() {
        let (work, sdk) = dhu_sandbox("dhu-newer");
        let plan = dhu_plan(&work, "android-sdk-license");
        let dir = emu_sdk::dhu::dir(sdk.root());
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("desktop-head-unit"), b"x").expect("exe");
        std::fs::write(dir.join("source.properties"), "Pkg.Revision=2.1\n").expect("props");
        assert!(plan.is_installed(sdk.root()), "r2.1 satisfies the plan's r2.0");
        let line = dhu_have_line(sdk.root());
        assert!(line.contains("r2.1") && !line.contains("r2.0"), "{line}");
        // No acceptance and an archive that doesn't exist: the early return fetches nothing.
        std::fs::remove_file(work.join("dhu.zip")).expect("rm");
        install_dhu(&sdk, &plan, &opts("-provision-dhu")).expect("kept");
        assert!(!sdk.downloads().exists());
        let _ = std::fs::remove_dir_all(work);
    }
}
