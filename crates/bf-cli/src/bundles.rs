use super::*;
use bf_bundle::{Graph, Stage};
fn output(data: &str, path: Option<&Path>) -> Result<(), String> {
    if let Some(path) = path {
        fs::write(path, data).map_err(|e| e.to_string())?
    } else {
        print!("{data}")
    }
    Ok(())
}
pub fn dispatch(cmd: &str, args: &[String]) -> Result<ExitCode, String> {
    let mut path = None;
    let mut out = None;
    let mut check = None;
    let mut locked = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--locked" => locked = true,
            "-o" if cmd != "lock" => {
                out = Some(PathBuf::from(
                    it.next()
                        .filter(|v| !v.starts_with('-'))
                        .ok_or("missing output")?,
                ))
            }
            "--check" if cmd == "audit" => {
                check = Some(
                    it.next()
                        .filter(|v| !v.starts_with('-'))
                        .ok_or("missing baseline")?,
                )
            }
            _ if !a.starts_with('-') && path.is_none() => path = Some(PathBuf::from(a)),
            _ => return Err(format!("invalid {cmd} argument {a}")),
        }
    }
    let mut dir = path.unwrap_or_else(|| PathBuf::from("."));
    if dir.ends_with("bundle.json") {
        dir.pop();
        if dir.as_os_str().is_empty() {
            dir.push(".");
        }
    }
    if cmd == "pack" {
        if locked {
            Graph::resolve(&dir, false, true)?;
        }
        let digest = bf_bundle::pack(&dir, &out.unwrap_or_else(|| dir.join("bundle.bfz")))?;
        println!("{digest}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut graph = Graph::resolve(&dir, cmd == "lock", locked)?;
    if cmd == "lock" && !locked {
        graph.pin_cargo()?;
    }
    if cmd == "audit" {
        if let Some(check) = check {
            let old = serde_json::from_slice(&fs::read(check).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            let diff = bf_bundle::audit::diff(&old, &graph.report)?;
            if diff != serde_json::json!({}) {
                eprintln!("{}", serde_json::to_string_pretty(&diff).unwrap());
                return Ok(ExitCode::FAILURE);
            }
        }
        output(
            &format!("{}\n", serde_json::to_string_pretty(&graph.report).unwrap()),
            out.as_deref(),
        )?;
    }
    if !locked
        && dir.is_dir()
        && (cmd == "lock" || graph.packages[&graph.root].manifest.kind == "app")
    {
        graph.save(&dir)?
    }
    Ok(ExitCode::SUCCESS)
}
pub fn prepare(path: &Path, tests: bool, locked: bool) -> Result<Option<Stage>, String> {
    prepare_inner(path, tests, locked, false)
}
pub fn prepare_build(path: &Path, locked: bool, library: bool) -> Result<Option<Stage>, String> {
    prepare_inner(path, false, locked, library)
}
fn prepare_inner(
    path: &Path,
    tests: bool,
    locked: bool,
    library: bool,
) -> Result<Option<Stage>, String> {
    let path = if path.ends_with("bundle.json") {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    } else {
        path
    };
    if !path.join("bundle.json").exists()
        && !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("bfz" | "zip")
        )
    {
        if locked {
            return Err("--locked requires a bundle".into());
        }
        return Ok(None);
    }
    let graph = Graph::resolve(path, tests, locked)?;
    if !tests && !library && graph.packages[&graph.root].manifest.kind != "app" {
        return Err("cannot run library".into());
    }
    if !locked && path.is_dir() {
        graph.save(path)?
    }
    Ok(Some(graph.stage(tests)?))
}
