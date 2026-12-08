//! Graph queries: `query`, `graph` and `affected`.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::files::Globs;
use crate::label::{self, Label, TaskRef};
use crate::plan::Plan;
use crate::relpath::RelPath;
use crate::workspace::Workspace;
use crate::{args, config};

/// Labels for a pattern. `//pkg` without a task name means every task in it.
fn targets(ws: &Workspace, ctx: &RelPath, s: &str) -> Result<Vec<Label>> {
    match label::parse_ref(s, ctx)? {
        TaskRef::Exact { pkg, name: None } => {
            let p = ws.package(&pkg)?.with_context(|| format!("no package `//{pkg}`"))?;
            Ok(p.tasks.keys().map(|n| Label::new(pkg.clone(), n.clone())).collect())
        }
        r => ws.resolve(&r, ctx, None, true),
    }
}

fn all_labels(ws: &Workspace) -> Result<Vec<Label>> {
    Ok(ws
        .all_packages()?
        .iter()
        .flat_map(|p| p.tasks.keys().map(move |n| Label::new(p.rel.clone(), n.clone())))
        .collect())
}

/// Plan for a set of tasks, as if one pattern named them all.
fn requests(labels: &[Label]) -> [Vec<crate::plan::Request>; 1] {
    [labels.iter().map(|l| (l.clone(), Vec::new())).collect()]
}

/// Evaluate `deps(expr)`, `rdeps(expr)` or a task pattern.
pub fn eval(ws: &Workspace, ctx: &RelPath, expr: &str) -> Result<BTreeSet<Label>> {
    let expr = expr.trim();
    let call = |name: &str| {
        expr.strip_prefix(name).and_then(|r| r.trim_start().strip_prefix('(')).and_then(|r| r.strip_suffix(')'))
    };
    if let Some(inner) = call("deps") {
        let start: Vec<Label> = eval(ws, ctx, inner)?.into_iter().collect();
        let plan = Plan::build(ws, &requests(&start))?;
        return Ok(plan.nodes.iter().map(|n| n.label.clone()).collect());
    }
    if let Some(inner) = call("rdeps") {
        let targets = eval(ws, ctx, inner)?;
        let plan = Plan::build(ws, &requests(&all_labels(ws)?))?;
        let hits: Vec<usize> = (0..plan.nodes.len()).filter(|&i| targets.contains(&plan.nodes[i].label)).collect();
        return Ok(plan
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, _)| hits.iter().any(|&h| plan.depends_on(*i, h)))
            .map(|(_, n)| n.label.clone())
            .collect());
    }
    if expr.contains(['(', ')']) {
        bail!("unknown query `{expr}`; try deps(<task>) or rdeps(<task>)");
    }
    Ok(targets(ws, ctx, expr)?.into_iter().collect())
}

pub fn graph(ws: &Workspace, ctx: &RelPath, tasks: &[String], format: &str) -> Result<String> {
    let labels = if tasks.is_empty() {
        all_labels(ws)?
    } else {
        tasks.iter().map(|t| targets(ws, ctx, t)).collect::<Result<Vec<_>>>()?.concat()
    };
    let plan = Plan::build(ws, &requests(&labels))?;
    let name = |i: usize| {
        let n = &plan.nodes[i];
        if n.args.is_empty() { n.label.short() } else { format!("{} {}", n.label.short(), shell_words::join(&n.args)) }
    };
    let mut out = String::new();
    match format {
        "dot" => {
            out.push_str("digraph giant {\n  rankdir=LR;\n");
            for (i, n) in plan.nodes.iter().enumerate() {
                let shape = if n.task.cached() { "box" } else { "ellipse" };
                writeln!(out, "  n{i} [label={:?}, shape={shape}];", name(i))?;
                for d in &n.deps {
                    writeln!(out, "  n{i} -> n{d};")?;
                }
            }
            out.push_str("}\n");
        }
        "mermaid" => {
            out.push_str("graph LR\n");
            for (i, n) in plan.nodes.iter().enumerate() {
                writeln!(out, "  n{i}[\"{}\"]", name(i).replace('"', "#quot;"))?;
                for d in &n.deps {
                    writeln!(out, "  n{i} --> n{d}")?;
                }
            }
        }
        _ => {
            // Roots first: nodes nothing else depends on.
            let depended: HashSet<usize> = plan.nodes.iter().flat_map(|n| n.deps.iter().copied()).collect();
            let mut seen = HashSet::new();
            for i in (0..plan.nodes.len()).filter(|i| !depended.contains(i)) {
                tree(&plan, i, "", "", &mut seen, &name, &mut out);
            }
        }
    }
    Ok(out)
}

fn tree(
    plan: &Plan,
    i: usize,
    lead: &str,
    child_lead: &str,
    seen: &mut HashSet<usize>,
    name: &dyn Fn(usize) -> String,
    out: &mut String,
) {
    let deps = &plan.nodes[i].deps;
    let repeat = !deps.is_empty() && !seen.insert(i);
    let _ = writeln!(out, "{lead}{}{}", name(i), if repeat { " (…)" } else { "" });
    if repeat {
        return;
    }
    for (k, &d) in deps.iter().enumerate() {
        let last = k + 1 == deps.len();
        let (l, c) = if last { ("└── ", "    ") } else { ("├── ", "│   ") };
        tree(plan, d, &format!("{child_lead}{l}"), &format!("{child_lead}{c}"), seen, name, out);
    }
}

/// Files changed between `since` and the working copy, workspace-relative.
fn changed_files(root: &Path, since: &str) -> Result<Vec<RelPath>> {
    let in_repo = |vcs: &str| root.ancestors().any(|d| d.join(vcs).exists());
    let lines = if in_repo(".jj") {
        run_lines(root, "jj", &["diff", "--name-only", "--from", since, "--to", "@"])?
    } else if in_repo(".git") {
        let mut v = run_lines(root, "git", &["diff", "--name-only", "--relative", since])?;
        v.extend(run_lines(root, "git", &["ls-files", "--others", "--exclude-standard"])?);
        v
    } else {
        anyhow::bail!("`affected` needs a jj or git repository to find changed files");
    };
    Ok(lines.iter().filter(|l| !l.is_empty()).filter_map(|l| RelPath::default().join(l).ok()).collect())
}

fn run_lines(dir: &Path, prog: &str, args: &[&str]) -> Result<Vec<String>> {
    let out = Command::new(prog).args(args).current_dir(dir).output().with_context(|| format!("running {prog}"))?;
    if !out.status.success() {
        bail!("{prog} {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

pub fn affected(ws: &Workspace, since: &str, names: &[String]) -> Result<Vec<Label>> {
    let changed = changed_files(&ws.root, since)?;
    affected_by(ws, &changed, names)
}

/// Tasks whose inputs include a changed file, plus everything depending on
/// them. Tasks without declared inputs count every file in their package.
/// A changed `giant.toml` or `dotenv` file affects all tasks in its package;
/// the root ones, whose env reaches every task, affect everything.
pub fn affected_by(ws: &Workspace, changed: &[RelPath], names: &[String]) -> Result<Vec<Label>> {
    let all = ws.all_packages()?;
    let config_changed: BTreeSet<&str> = all
        .iter()
        .filter(|p| {
            let files = [p.rel.join(config::FILE_NAME).ok(), p.dotenv.clone()];
            files.into_iter().flatten().any(|f| changed.contains(&f))
        })
        .map(|p| p.rel.as_str())
        .collect();
    if config_changed.contains("") {
        return Ok(filter_names(all_labels(ws)?, names));
    }
    let owner = |f: &RelPath| all.iter().map(|p| &p.rel).filter(|p| f.is_under(p)).max_by_key(|p| p.len());
    let owners: Vec<Option<&RelPath>> = changed.iter().map(owner).collect();
    // A changed `[workspace] inputs` file changes the key of every cached task.
    let (ws_inputs, _, _) = crate::job::split_inputs(&ws.settings.inputs, &RelPath::default())?;
    let ws_globs = Globs::new(&ws_inputs, &[])?;
    let ws_changed = changed.iter().any(|f| ws_globs.is_match(f));

    let plan = Plan::build(ws, &requests(&all_labels(ws)?))?;
    let mut hit = vec![false; plan.nodes.len()];
    for (i, n) in plan.nodes.iter().enumerate() {
        let pkg = &n.label.pkg;
        hit[i] = match &n.task.inputs {
            Some(inputs) => {
                // An argument can take any value, so it matches any path segment.
                let any: Vec<_> =
                    args::parse_spec(&n.task.args)?.iter().map(|p| (p.name().to_string(), vec!["*".into()])).collect();
                let (inc, exc, _) = crate::job::split_inputs(&args::substitute_list(inputs, &any, &[])?, &n.label.pkg)?;
                let globs = Globs::new(&inc, &exc)?;
                ws_changed || changed.iter().any(|f| globs.is_match(f))
            }
            None => owners.contains(&Some(pkg)),
        } || config_changed.contains(pkg.as_str());
    }
    // Nodes are in dependency order, so one pass propagates to dependents.
    for i in 0..plan.nodes.len() {
        if plan.nodes[i].deps.iter().any(|&d| hit[d]) {
            hit[i] = true;
        }
    }
    let labels: BTreeSet<Label> =
        plan.nodes.iter().zip(&hit).filter(|(_, h)| **h).map(|(n, _)| n.label.clone()).collect();
    Ok(filter_names(labels, names))
}

fn filter_names(labels: impl IntoIterator<Item = Label>, names: &[String]) -> Vec<Label> {
    labels.into_iter().filter(|l| names.is_empty() || names.contains(&l.name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn ws(files: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, text) in files {
            let p = tmp.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        let ws = Workspace::discover(tmp.path()).unwrap();
        (tmp, ws)
    }

    fn repo() -> (tempfile::TempDir, Workspace) {
        ws(&[
            ("giant.toml", "[workspace]\ninputs = ['tool.lock']\n[task]\nlint = 'x'\n"),
            (
                "libs/auth/giant.toml",
                "[task.build]\nrun='b'\ninputs=['src/**']\noutputs=['out']\n[task.test]\nrun='t'\ndeps=[':build']\n",
            ),
            ("svc/api/giant.toml", "[task.build]\nrun='b'\ndeps=['//libs/auth']\n[task.test]\nrun='t'\n"),
            ("svc/web/giant.toml", "[task]\ntest = 't'\n"),
        ])
    }

    fn names(v: impl IntoIterator<Item = Label>) -> Vec<String> {
        v.into_iter().map(|l| l.short()).collect()
    }

    #[test]
    fn deps_and_rdeps() {
        let (_t, ws) = repo();
        assert_eq!(
            names(eval(&ws, &"".into(), "deps(//svc/api:build)").unwrap()),
            ["libs/auth:build", "svc/api:build"]
        );
        assert_eq!(
            names(eval(&ws, &"".into(), "rdeps(//libs/auth:build)").unwrap()),
            ["libs/auth:build", "libs/auth:test", "svc/api:build"]
        );
        assert_eq!(names(eval(&ws, &"".into(), "//svc/api").unwrap()), ["svc/api:build", "svc/api:test"]);
        assert!(eval(&ws, &"".into(), "nope(x)").is_err());
    }

    #[test]
    fn affected_follows_inputs_and_ownership() {
        let (_t, ws) = repo();
        let a = |files: &[&str]| {
            names(affected_by(&ws, &files.iter().map(|&s| s.into()).collect::<Vec<_>>(), &[]).unwrap())
        };
        assert_eq!(a(&["libs/auth/src/lib.rs"]), ["libs/auth:build", "libs/auth:test", "svc/api:build"]);
        // Not an input of build, but test has no inputs and owns the package.
        assert_eq!(a(&["libs/auth/README.md"]), ["libs/auth:test"]);
        assert_eq!(a(&["svc/web/index.html"]), ["svc/web:test"]);
        assert_eq!(a(&["README.md"]), ["lint"]);
        assert_eq!(a(&["tool.lock"]), ["lint", "libs/auth:build", "libs/auth:test", "svc/api:build"]);
        assert_eq!(a(&["giant.toml"]).len(), 6);
        assert_eq!(a(&["libs/auth/giant.toml"]), ["libs/auth:build", "libs/auth:test", "svc/api:build"]);
    }

    #[test]
    fn arguments_in_inputs_match_any_value() {
        let (_t, ws) = ws(&[(
            "giant.toml",
            "[workspace]\n[task.build]\nargs = ['p=dev']\nrun = 'b'\ninputs = ['src/{{p}}/**']\n",
        )]);
        assert_eq!(names(affected_by(&ws, &["src/release/a.rs".into()], &[]).unwrap()), ["build"]);
    }

    #[test]
    fn dotenv_changes_affect_their_package() {
        let (_t, ws) = ws(&[
            ("giant.toml", "dotenv = '.env'\n[workspace]\n[task.r]\nrun = 'r'\ninputs = ['r.txt']\n"),
            (".env", "A=1\n"),
            ("p/giant.toml", "dotenv = '../p.env'\n[task.t]\nrun = 't'\ninputs = ['t.txt']\n"),
            ("p.env", "B=1\n"),
        ]);
        let a = |f: &str| names(affected_by(&ws, &[f.into()], &[]).unwrap());
        assert_eq!(a("p.env"), ["p:t"]);
        assert_eq!(a(".env"), ["r", "p:t"]);
    }

    #[test]
    fn graph_formats() {
        let (_t, ws) = repo();
        let t = graph(&ws, &"".into(), &["//svc/api:build".into()], "tree").unwrap();
        assert_eq!(t, "svc/api:build\n└── libs/auth:build\n");
        let d = graph(&ws, &"".into(), &["//svc/api:build".into()], "dot").unwrap();
        assert!(d.contains("n1 -> n0;"), "{d}");
        let m = graph(&ws, &"".into(), &["//svc/api:build".into()], "mermaid").unwrap();
        assert!(m.contains("n1 --> n0"), "{m}");
    }
}
