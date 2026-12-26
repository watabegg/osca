use super::common::*;
use serde_json::{json, Value};
use std::fs;

fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.cfg["build_limits"]["prediction"] = json!({"max_jobs":4,"memory_mib":8192});
    f.save();
    f.tool(
        "go",
        r#"if [ -f holding ]; then
        i=0; while [ ! -e done ] && [ $i -lt 200 ]; do sleep .05; i=$((i+1)); done
    fi"#,
    );
    f
}
fn report(f: &Fixture, args: &[&str]) -> Value {
    let out = f.cmd("cli").args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
// Seed measured samples with deterministic usage so host load cannot affect admission.
fn train(f: &Fixture, op: &str, cores: u64) {
    assert!(f.cmd("go").arg(op).status().unwrap().success());
    seed(f, cores);
}
fn seed(f: &Fixture, cores: u64) {
    let dir = f.path("state/events");
    let file = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|s| s == "jsonl"))
        .unwrap()
        .path();
    let text = fs::read_to_string(file).unwrap();
    let mut sample = serde_json::from_str::<Value>(text.lines().last().unwrap()).unwrap()
        ["prediction"]["actual"]
        .take();
    sample["elapsed_us"] = json!(1000000);
    sample["usage"] = json!({"cpu_us":cores*1000000,"peak_bytes":1048576});
    let path = dir.join(format!(
        "shadow-v1-{:02x}.json",
        sample["key"]["operation"].as_u64().unwrap() % 128
    ));
    let mut rows: Vec<Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    rows.retain(|r| r["key"] != sample["key"]);
    rows.extend(vec![sample; 5]);
    fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
}
#[test]
fn expands_only_for_known_jobs_and_replays() {
    let f = fixture();
    let explain = || report(&f, &["explain", "--json", "--", "go", "build"]);
    assert_eq!(explain()["reservation"]["trusted"], false);
    train(&f, "build", 1);
    assert_eq!(explain()["reservation"]["cpu_percent"], 125);
    fs::write(f.path("holding"), "").unwrap();
    let mut jobs: Vec<_> = (0..5)
        .map(|_| f.cmd("go").arg("build").spawn().unwrap())
        .collect();
    wait(|| f.count("b-") == 4 && f.count("q-") == 1);
    fs::write(f.path("done"), "").unwrap();
    for j in &mut jobs {
        assert!(j.wait().unwrap().success())
    }
    let r = report(&f, &["simulate", "--json"]);
    assert!(r["trusted"].as_u64().unwrap() > 0);
    assert_eq!(r["fifo"]["jobs"], r["predicted"]["jobs"]);
}
#[test]
fn only_one_successor_passes_the_head() {
    let f = fixture();
    train(&f, "test", 7);
    train(&f, "build", 1);
    fs::write(f.path("holding"), "").unwrap();
    let mut first = f.cmd("go").arg("build").spawn().unwrap();
    wait(|| f.count("b-") == 1);
    let mut heavy = f.cmd("go").arg("test").spawn().unwrap();
    wait(|| f.count("q-") == 1);
    let mut second = f.cmd("go").arg("build").spawn().unwrap();
    wait(|| f.count("b-") == 2 && f.count("q-") == 1);
    let mut third = f.cmd("go").arg("build").spawn().unwrap();
    wait(|| f.count("q-") == 2);
    let j = report(&f, &["jobs", "--json"]);
    assert_eq!(j["waiting"][0]["passed"], true);
    fs::write(f.path("done"), "").unwrap();
    for j in [&mut first, &mut heavy, &mut second, &mut third] {
        assert!(j.wait().unwrap().success())
    }
}

#[test]
fn workspace_history_only_trusted_for_the_selected_package() {
    let f = fixture();
    f.tool("npm", "exit 0");
    assert!(f
        .cmd("npm")
        .args(["--workspace", "light", "run", "build"])
        .status()
        .unwrap()
        .success());
    seed(&f, 1);
    for (selector, expected) in [
        ("--workspace light", true),
        ("--workspace=light", true),
        ("-w light", true),
        ("--workspace heavy", false),
        ("--workspace=heavy", false),
        ("-w heavy", false),
        ("--workspace light -w heavy", false),
        ("--workspaces", false),
        ("", false),
    ] {
        let mut args = vec!["explain", "--json", "--", "npm"];
        args.extend(selector.split_whitespace());
        args.extend(["run", "build"]);
        let r = report(&f, &args);
        assert_eq!(r["reservation"]["trusted"], expected, "{selector}: {r}");
        assert_eq!(r["prediction"]["basis"] == "exact", expected);
    }
}
