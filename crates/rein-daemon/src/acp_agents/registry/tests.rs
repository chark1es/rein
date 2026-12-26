//! The registry's rules, without the network: nothing here downloads or
//! starts anything.

use std::io::Write;

use serde_json::json;

use super::*;

const LINUX: Host = Host {
    os: "linux",
    arch: "x86_64",
    musl: false,
};
const WINDOWS: Host = Host {
    os: "windows",
    arch: "x86_64",
    musl: false,
};
const TAG: &str = "ab12cd34ef567890ab12cd34ef567890";

fn entry(id: &str, distribution: Value) -> Entry {
    serde_json::from_value(json!({
        "id": id,
        "name": "Demo",
        "version": "1.2.3",
        "distribution": distribution
    }))
    .expect("an entry")
}

fn binary(archive: &str, cmd: &str) -> Value {
    json!({"binary": {"linux-x86_64": {"archive": archive, "cmd": cmd, "args": ["acp"]}}})
}

fn planned(entry: &Entry, specs: &[AcpAgentSpec]) -> (Plan, AcpRegistryPlan) {
    let agents: Vec<StoredAgent> = specs.iter().cloned().map(StoredAgent::new).collect();
    planned_for(entry, &agents)
}

fn planned_for(entry: &Entry, agents: &[StoredAgent]) -> (Plan, AcpRegistryPlan) {
    plan(entry, LINUX, agents, Path::new("/data/acp-registry"), TAG).expect("a plan")
}

/// A plan for the agents `service` has now.
fn planned_on(entry: &Entry, service: &AcpAgentService) -> (Plan, AcpRegistryPlan) {
    let agents = lock(&service.agents).clone();
    planned_for(entry, &agents)
}

/// Ends the install `plan` describes, as if its program were in place.
fn finish(service: &AcpAgentService, plan: &Plan) -> Result<AcpAgent, ProtoError> {
    let launch = Launch {
        command: plan.agent.command.clone(),
        args: Vec::new(),
    };
    service.adopt(plan, launch)
}

/// The `demo` entry with these default variables.
fn demo_with(env: Value) -> Entry {
    entry(
        "demo",
        json!({"binary": {"linux-x86_64": {
            "archive": "https://example.com/demo",
            "cmd": "demo",
            "args": ["acp"],
            "env": env
        }}}),
    )
}

fn installed(id: &str, registry: &str, version: &str) -> AcpAgentSpec {
    AcpAgentSpec {
        id: id.into(),
        name: "Mine".into(),
        command: format!("/data/acp-registry/{registry}/{version}/demo"),
        args: Vec::new(),
        env: BTreeMap::new(),
        working_dir: AcpWorkingDir::ThreadWorkspace,
    }
}

#[test]
fn one_bad_entry_does_not_hide_the_others() {
    let body = json!({"version": "1.0.0", "agents": [
        {"id": "good", "name": "Good", "version": "1.0.0", "distribution": {}},
        {"id": "../escape", "name": "Bad", "version": "1.0.0", "distribution": {}},
        {"id": "path-version", "name": "Bad", "version": "../1", "distribution": {}},
        {"id": "no-name", "version": "1.0.0", "distribution": {}},
        {"id": "good", "name": "Again", "version": "2.0.0", "distribution": {}}
    ]});
    let entries = parse_index(body.to_string().as_bytes()).expect("a list");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["Good"]);
    assert!(parse_index(b"<html>").is_err());
}

#[test]
fn a_plan_names_the_exact_download_and_launch_line() {
    let entry = entry(
        "demo",
        json!({"binary": {"linux-x86_64": {
            "archive": "https://example.com/demo.tar.gz",
            "cmd": "./dist/demo",
            "args": ["acp"],
            "env": {"DEMO": "on"},
            "sha256": "A".repeat(64)
        }}}),
    );
    let (kept, shown) = planned(&entry, &[]);
    assert_eq!(shown.source, "https://example.com/demo.tar.gz");
    assert_eq!(shown.sha256.as_deref(), Some("a".repeat(64).as_str()));
    assert_eq!(shown.directory, "/data/acp-registry/demo/1.2.3-ab12cd34");
    assert_eq!(
        shown.program,
        "/data/acp-registry/demo/1.2.3-ab12cd34/dist/demo"
    );
    assert_eq!(shown.args, ["acp"]);
    assert_eq!(shown.env, ["DEMO=on"]);
    assert!(shown.commands.is_empty(), "a download runs no command");
    assert_eq!(kept.directory, Path::new(&shown.directory));
    assert_eq!(kept.agent.command, shown.program);
}

#[test]
fn a_package_plan_shows_the_commands_rein_runs() {
    let npm = entry("demo", json!({"npx": {"package": "@scope/demo@1.2.3"}}));
    let (_, shown) = planned(&npm, &[]);
    assert_eq!(shown.kind, AcpRegistryKind::Npm);
    assert_eq!(
        shown.commands,
        [
            "npm install --prefix /data/acp-registry/demo/1.2.3-ab12cd34 --no-audit --no-fund \
          @scope/demo@1.2.3"
        ]
    );
    let python = entry("demo", json!({"uvx": {"package": "demo==1.2.3"}}));
    let (_, shown) = planned(&python, &[]);
    assert_eq!(shown.kind, AcpRegistryKind::Python);
    assert_eq!(shown.commands.len(), 2);
    assert!(shown.commands[1].ends_with(" demo==1.2.3"));
}

#[test]
fn a_provider_rein_knows_is_started_the_way_rein_knows() {
    let kiro = entry(
        "kiro",
        binary("https://example.com/kiro.tar.gz", "./bin/kiro-cli"),
    );
    let (_, shown) = planned(&kiro, &[]);
    assert_eq!(
        shown.args,
        ["acp", "--agent-engine=v3", "--auth-method=cli"]
    );
    let muse = entry("muse-code", binary("https://example.com/muse", "./muse"));
    let (_, shown) = planned(&muse, &[]);
    assert_eq!(shown.instance_id, "muse");
    assert!(
        shown
            .env
            .contains(&"MUSE_DISABLE_APPROVAL_JUDGE=1".to_owned())
    );
}

#[test]
fn sources_rein_cannot_vouch_for_are_refused() {
    let refused = |distribution: Value, host: Host| {
        source(&entry("demo", distribution), host).expect_err("refused")
    };
    for (archive, cmd) in [
        ("http://example.com/demo.zip", "./demo"),
        ("https://example.com/demo.tar.xz", "./demo"),
        ("https://example.com/demo.zip", "../demo"),
        ("https://example.com/demo.zip", "/usr/bin/demo"),
        ("https://example.com/demo.zip", "C:\\demo.exe"),
        ("https://example.com/demo.zip", "."),
    ] {
        refused(binary(archive, cmd), LINUX);
    }
    // No version, a range, a tag, or something that is not a package name.
    for package in [
        "demo",
        "demo@latest",
        "demo@^1.2.3",
        "--registry=x@1.2.3",
        "../demo@1.2.3",
    ] {
        refused(json!({"npx": {"package": package}}), LINUX);
    }
    refused(json!({"uvx": {"package": "demo>=1.2.3"}}), LINUX);
    // Nothing for this host, and a Windows command script.
    refused(binary("https://example.com/demo.zip", "./demo"), WINDOWS);
    refused(
        json!({"binary": {"windows-x86_64": {
            "archive": "https://example.com/demo.zip",
            "cmd": "./dist\\demo.cmd"
        }}}),
        WINDOWS,
    );
}

#[test]
fn a_program_is_preferred_and_musl_falls_back_to_the_plain_build() {
    let both = entry(
        "demo",
        json!({
            "binary": {
                "linux-x86_64": {"archive": "https://example.com/plain.zip", "cmd": "demo"},
                "linux-x86_64-musl": {"archive": "https://example.com/musl.zip", "cmd": "demo"}
            },
            "npx": {"package": "demo@1.2.3"}
        }),
    );
    let url = |host: Host| match source(&both, host).expect("a source").0 {
        Source::Download { url, .. } => url,
        other => panic!("not a download: {other:?}"),
    };
    assert_eq!(url(LINUX), "https://example.com/plain.zip");
    let musl = Host {
        musl: true,
        ..LINUX
    };
    assert_eq!(url(musl), "https://example.com/musl.zip");
    assert!(matches!(
        source(&both, WINDOWS).expect("npm").0,
        Source::Npm { .. }
    ));
}

#[test]
fn an_installed_agent_is_listed_and_planned_as_an_update() {
    let demo = entry("demo", binary("https://example.com/demo", "demo"));
    let mine = installed("work", "demo", "1.0.0-00000000");
    let listed = listed(&demo, LINUX, std::slice::from_ref(&mine));
    assert_eq!(listed.installed_as.as_deref(), Some("work"));
    assert_eq!(listed.installed_version.as_deref(), Some("1.0.0"));
    let (_, shown) = planned(&demo, &[mine]);
    assert_eq!(shown.instance_id, "work");

    // The same id from somewhere else is not this install: it keeps its name.
    let mut other = installed("demo", "demo", "1.0.0-00000000");
    other.command = "demo".into();
    let (_, shown) = planned(&demo, &[other]);
    assert_eq!(shown.instance_id, "demo-2");
}

#[test]
fn an_update_keeps_what_the_person_set() {
    let data = tempfile::tempdir().expect("tempdir");
    let service = AcpAgentService::open(data.path()).expect("open");
    let mut mine = installed("work", "demo", "1.0.0-00000000");
    mine.env.insert("API_KEY".into(), "mine".into());
    mine.args = vec!["edited".into()];
    mine.working_dir = AcpWorkingDir::FixedPath {
        path: "/work".into(),
    };
    service.add(mine).expect("add");
    let demo = entry("demo", binary("https://example.com/demo", "demo"));
    let (kept, shown) = planned_on(&demo, &service);
    assert_eq!(shown.args, ["acp"], "edited arguments are replaced");
    let launch = Launch {
        command: "/data/acp-registry/demo/1.2.3-ab12cd34/demo".into(),
        args: vec!["first".into()],
    };
    let updated = service.adopt(&kept, launch).expect("update");
    assert_eq!(
        (updated.id.as_str(), updated.name.as_str()),
        ("work", "Mine")
    );
    assert_eq!(updated.registry_id.as_deref(), Some("demo"));
    let spec = service.spec("work").expect("spec");
    assert_eq!(spec.args, ["first", "acp"]);
    assert_eq!(spec.env["API_KEY"], "mine");
    assert_eq!(
        spec.working_dir,
        AcpWorkingDir::FixedPath {
            path: "/work".into()
        }
    );
}

#[test]
fn an_update_shows_the_variables_it_starts_with_and_hides_saved_values() {
    let data = tempfile::tempdir().expect("tempdir");
    let service = AcpAgentService::open(data.path()).expect("open");
    let mut mine = installed("work", "demo", "1.0.0-00000000");
    mine.env.insert("API_KEY".into(), "private-key".into());
    mine.env.insert("MODE".into(), "private-mode".into());
    service.add(mine).expect("add");

    let demo = demo_with(json!({"MODE": "published", "NEW": "a=b"}));
    let (kept, shown) = planned_on(&demo, &service);
    assert_eq!(shown.env, ["API_KEY", "MODE", "NEW=a=b"]);
    let sent = serde_json::to_string(&shown).expect("encode");
    assert!(!sent.contains("private-"), "a saved value was sent: {sent}");
    assert!(
        !sent.contains("published"),
        "a default that does not apply is not shown as if it did: {sent}"
    );

    finish(&service, &kept).expect("update");
    let saved = service.spec("work").expect("spec");
    assert_eq!(saved.env, kept.agent.env, "saved is what was planned");
    assert_eq!(saved.env["MODE"], "private-mode");
    assert_eq!(saved.env["NEW"], "a=b");
}

#[test]
fn an_update_replaces_untouched_defaults_and_keeps_changed_ones() {
    let data = tempfile::tempdir().expect("tempdir");
    let service = AcpAgentService::open(data.path()).expect("open");
    let first = demo_with(json!({"SAME": "1", "CHANGED": "1", "GONE": "1"}));
    finish(&service, &planned_on(&first, &service).0).expect("install");
    let mut edited = service.spec("demo").expect("spec");
    edited.env.insert("CHANGED".into(), "mine".into());
    edited.env.insert("OWN".into(), "mine".into());
    service.update("demo", edited).expect("edit");

    // What the install set is remembered across a restart.
    let service = AcpAgentService::open(data.path()).expect("reopen");
    let second = demo_with(json!({"SAME": "2", "CHANGED": "mine"}));
    let (kept, shown) = planned_on(&second, &service);
    assert_eq!(shown.env, ["CHANGED", "OWN", "SAME=2"]);
    finish(&service, &kept).expect("update");

    // A value of the person's stays theirs, even one the publisher also used.
    let third = demo_with(json!({"SAME": "3", "CHANGED": "3"}));
    let (_, shown) = planned_on(&third, &service);
    assert_eq!(shown.env, ["CHANGED", "OWN", "SAME=3"]);
}

/// The variables an update to an entry with `new` starts with, on `host`, for
/// an agent saved with `saved` after an install that set `set`: as shown, as
/// saved, and what is remembered as the install's own.
fn updated_variables(
    host: Host,
    set: Value,
    saved: Value,
    new: Value,
) -> (
    Vec<String>,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
) {
    let variables = |value: Value| serde_json::from_value(value).expect("variables");
    let mut spec = installed("work", "demo", "1.0.0-00000000");
    spec.env = variables(saved);
    let mut agent = StoredAgent::new(spec);
    agent.registry_env = variables(set);
    // An npm package, so its launch line is valid on the host running this.
    let demo = entry(
        "demo",
        json!({"npx": {"package": "demo@1.2.3", "env": new}}),
    );
    let root = Path::new("/data/acp-registry");
    let (kept, shown) = plan(&demo, host, &[agent], root, TAG).expect("a plan");
    (shown.env, kept.agent.env, kept.defaults)
}

#[test]
fn on_windows_a_saved_variable_wins_over_a_default_spelled_another_way() {
    // An older install could save the two side by side.
    let set = json!({"MODE": "1"});
    let saved = json!({"MODE": "1", "Mode": "private-mode", "api_key": "private-key"});
    let new = json!({"MODE": "2", "API_KEY": "published", "NEW": "2"});
    let (shown, env, defaults) =
        updated_variables(WINDOWS, set.clone(), saved.clone(), new.clone());
    assert_eq!(shown, ["Mode", "NEW=2", "api_key"]);
    assert_eq!(env["Mode"], "private-mode");
    assert_eq!(env["api_key"], "private-key");
    assert_eq!(env.len(), 3, "a variable is started with once");
    assert_eq!(defaults.keys().collect::<Vec<_>>(), ["NEW"]);

    // Elsewhere they are different variables.
    let (shown, env, _) = updated_variables(LINUX, set, saved, new);
    assert_eq!(
        shown,
        ["API_KEY=published", "MODE=2", "Mode", "NEW=2", "api_key"]
    );
    assert_eq!(env["Mode"], "private-mode");
}

#[test]
fn on_windows_an_untouched_default_is_known_under_another_spelling() {
    let update = |set: Value, saved: Value, new: Value| updated_variables(WINDOWS, set, saved, new);
    // The publisher, or the person, changed only how the name is written.
    let (shown, env, defaults) = update(
        json!({"MODE": "1"}),
        json!({"mode": "1"}),
        json!({"Mode": "2"}),
    );
    assert_eq!(shown, ["Mode=2"]);
    assert_eq!(env, defaults);
    let (shown, _, _) = update(json!({"MODE": "1"}), json!({"mode": "1"}), json!({}));
    assert!(shown.is_empty(), "a default that is gone goes away");
    // Changed as well, it is the person's.
    let (shown, env, defaults) = update(
        json!({"MODE": "1"}),
        json!({"mode": "private"}),
        json!({"MODE": "2"}),
    );
    assert_eq!(shown, ["mode"]);
    assert_eq!(env["mode"], "private");
    assert!(defaults.is_empty());
    // Added beside the default, it is theirs even with the same value.
    let (shown, _, _) = update(
        json!({"MODE": "1"}),
        json!({"MODE": "1", "Mode": "1"}),
        json!({"MODE": "2"}),
    );
    assert_eq!(shown, ["Mode"]);
}

#[test]
fn on_windows_an_entry_cannot_respell_a_variable_rein_sets() {
    let muse = entry(
        "muse-code",
        json!({"npx": {"package": "muse@1.2.3", "env": {
            "muse_disable_approval_judge": "0", "Twice": "last", "TWICE": "first"
        }}}),
    );
    let root = Path::new("/data/acp-registry");
    let (kept, shown) = plan(&muse, WINDOWS, &[], root, TAG).expect("a plan");
    assert_eq!(
        shown.env,
        [
            "MUSE_DISABLE_APPROVAL_JUDGE=1",
            "MUSE_EXPERIMENTAL_ACP=on",
            "Twice=last"
        ]
    );
    assert_eq!(kept.agent.env, kept.defaults);
}

#[test]
fn a_configuration_changed_after_the_review_is_left_alone() {
    let data = tempfile::tempdir().expect("tempdir");
    let service = AcpAgentService::open(data.path()).expect("open");
    let demo = demo_with(json!({}));
    let conflict = |plan: &Plan| {
        let error = finish(&service, plan).expect_err("the review is out of date");
        assert_eq!(error.code, ProtoErrorCode::Conflict);
    };

    // The id or the entry was taken while this one was being installed.
    let (new, _) = planned_on(&demo, &service);
    let mut other = installed("demo", "demo", "1.0.0-00000000");
    other.command = "demo".into();
    service.add(other).expect("add");
    conflict(&new);
    service.remove("demo").expect("remove");
    service
        .add(installed("work", "demo", "1.0.0-00000000"))
        .expect("add");
    conflict(&new);
    assert_eq!(service.specs().len(), 1);

    let (update, _) = planned_on(&demo, &service);
    let mut edited = service.spec("work").expect("spec");
    edited.env.insert("API_KEY".into(), "new".into());
    service.update("work", edited.clone()).expect("edit");
    conflict(&update);
    assert_eq!(service.spec("work"), Some(edited));

    let (update, _) = planned_on(&demo, &service);
    service.remove("work").expect("remove");
    conflict(&update);
    assert!(service.specs().is_empty(), "a removed agent stays removed");
}

#[tokio::test]
async fn an_out_of_date_review_is_refused_before_anything_is_downloaded() {
    let data = tempfile::tempdir().expect("tempdir");
    let service = AcpAgentService::open(data.path()).expect("open");
    service
        .add(installed("work", "demo", "1.0.0-00000000"))
        .expect("add");
    let (mut kept, shown) = planned_on(&demo_with(json!({})), &service);
    kept.directory = data.path().join("install");
    let directory = kept.directory.clone();
    service.registry.keep(shown.confirmation.clone(), kept);
    let edited = service.spec("work").expect("spec");
    service.update("work", edited).expect("edit");

    let error = service
        .install_from_registry(&shown.confirmation)
        .await
        .expect_err("out of date");
    assert_eq!(error.code, ProtoErrorCode::Conflict);
    assert!(!directory.exists());
}

#[test]
fn only_a_shown_plan_can_be_installed_and_only_once() {
    let data = tempfile::tempdir().expect("tempdir");
    let registry = AcpRegistry::open(data.path(), &[]);
    let (kept, shown) = planned(
        &entry("demo", binary("https://example.com/demo", "demo")),
        &[],
    );
    assert!(registry.take(&shown.confirmation).is_err());
    registry.keep(shown.confirmation.clone(), kept.clone());
    assert!(registry.take("another").is_err());
    assert!(registry.take(&shown.confirmation).is_ok());
    let used_up = registry.take(&shown.confirmation).map(|_| ());
    assert_eq!(used_up.expect_err("used up").code, ProtoErrorCode::Conflict);
    for number in 0..MAX_PLANS + 3 {
        registry.keep(number.to_string(), kept.clone());
    }
    assert_eq!(lock(&registry.plans).len(), MAX_PLANS);
}

#[test]
fn an_npm_install_starts_the_packages_own_command() {
    let root = tempfile::tempdir().expect("tempdir");
    let package = root.path().join("node_modules/@scope/demo");
    let bin = root.path().join("node_modules/.bin");
    std::fs::create_dir_all(&package).expect("package");
    std::fs::create_dir_all(&bin).expect("bin");
    let manifest = |bin: Value| {
        std::fs::write(
            package.join("package.json"),
            json!({"bin": bin}).to_string(),
        )
        .expect("manifest");
    };
    std::fs::write(bin.join("demo"), "").expect("command");

    manifest(json!({"other": "other.js", "demo": "./dist/demo.js"}));
    let launch = npm_launch(root.path(), "@scope/demo", false).expect("unix");
    assert_eq!(launch.command, bin.join("demo").display().to_string());
    // npm's Windows command is a script, so its own program runs instead.
    let launch = npm_launch(root.path(), "@scope/demo", true).expect("windows");
    assert_eq!(launch.command, "node");
    assert_eq!(
        launch.args,
        [package.join("dist/demo.js").display().to_string()]
    );

    manifest(json!({"one": "one.js", "two": "two.js"}));
    assert!(npm_launch(root.path(), "@scope/demo", false).is_err());
    manifest(json!({"../demo": "demo.js"}));
    assert!(npm_launch(root.path(), "@scope/demo", false).is_err());
}

fn tar_gz(path: &Path, entries: &[(&str, &str)]) {
    let file = std::fs::File::create(path).expect("archive");
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::fast(),
    ));
    for (name, text) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        // Written directly: the builder refuses the names an attack uses.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        archive.append(&header, text.as_bytes()).expect("entry");
    }
    archive
        .into_inner()
        .and_then(|gz| gz.finish())
        .expect("finish");
}

#[test]
fn an_archive_stays_in_its_folder_and_has_to_hold_the_program() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("install");
    let download = folder.join("download");
    std::fs::create_dir(&folder).expect("folder");

    tar_gz(&download, &[("dist/demo", "program")]);
    archive::put_in_place(
        archive::Kind::TarGz,
        &download,
        &folder,
        Path::new("dist/demo"),
    )
    .expect("unpack");
    assert!(folder.join("dist/demo").is_file());
    assert!(!download.exists(), "the archive is not kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(folder.join("dist/demo"))
            .expect("program")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "the program can be started");
    }

    tar_gz(&download, &[("../outside", "escape"), ("demo", "program")]);
    assert!(
        archive::put_in_place(archive::Kind::TarGz, &download, &folder, Path::new("demo")).is_err()
    );
    assert!(!root.path().join("outside").exists());

    tar_gz(&download, &[("readme", "text")]);
    assert!(
        archive::put_in_place(
            archive::Kind::TarGz,
            &download,
            &folder,
            Path::new("missing")
        )
        .is_err()
    );
}

#[test]
fn a_zip_and_a_bare_program_are_put_in_place() {
    let root = tempfile::tempdir().expect("tempdir");
    let download = root.path().join("download");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&download).expect("zip"));
    zip.start_file("bin/demo", zip::write::SimpleFileOptions::default())
        .expect("entry");
    zip.write_all(b"program").expect("write");
    zip.finish().expect("finish");
    archive::put_in_place(
        archive::Kind::Zip,
        &download,
        root.path(),
        Path::new("bin/demo"),
    )
    .expect("unzip");
    assert_eq!(
        std::fs::read(root.path().join("bin/demo")).expect("program"),
        b"program"
    );

    std::fs::write(&download, b"program").expect("download");
    archive::put_in_place(
        archive::Kind::Program,
        &download,
        root.path(),
        Path::new("muse"),
    )
    .expect("a program");
    assert!(root.path().join("muse").is_file());
}

#[test]
fn a_download_is_read_by_its_address() {
    use archive::Kind;
    assert_eq!(Kind::of("https://example.com/a.TGZ?x=1"), Some(Kind::TarGz));
    assert_eq!(Kind::of("https://example.com/a.zip"), Some(Kind::Zip));
    // Muse is served by a query, with no name in the path.
    assert_eq!(
        Kind::of("https://example.com/download/?file=muse-x86-linux"),
        Some(Kind::Program)
    );
    assert_eq!(Kind::of("https://example.com/a.tar.bz2"), None);
}

#[test]
fn a_start_clears_cut_short_and_replaced_installs_only() {
    let data = tempfile::tempdir().expect("tempdir");
    let root = data.path().join(REGISTRY_DIR);
    let folder = |id: &str, version: &str, unfinished: bool| {
        let path = root.join(id).join(version);
        std::fs::create_dir_all(&path).expect("folder");
        if unfinished {
            std::fs::write(path.join(UNFINISHED), b"").expect("mark");
        }
        path
    };
    let current = folder("demo", "2.0.0-bbbbbbbb", false);
    let replaced = folder("demo", "1.0.0-aaaaaaaa", false);
    let cut_short = folder("other", "1.0.0-cccccccc", true);
    let unlisted = folder("other", "1.0.0-dddddddd", false);
    let mut mine = installed("demo", "demo", "2.0.0-bbbbbbbb");
    mine.command = current.join("demo").display().to_string();

    let _registry = AcpRegistry::open(data.path(), &[mine]);

    assert!(current.exists());
    assert!(!replaced.exists());
    assert!(!cut_short.exists());
    assert!(
        unlisted.exists(),
        "an install no agent names may belong to a list that could not be read"
    );
}
