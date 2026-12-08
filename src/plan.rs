//! Turning requested tasks into a dependency graph.

use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Context, Result, bail};

use crate::config::TaskConfig;
use crate::label::{self, Label, TaskRef};
use crate::workspace::Workspace;

pub struct Node {
    pub label: Label,
    pub args: Vec<String>,
    pub task: Rc<TaskConfig>,
    /// Real dependencies: their outputs feed this task's cache key.
    pub deps: Vec<usize>,
    /// Ordering only: requested on the command line before this one.
    pub after: Vec<usize>,
}

pub struct Plan {
    pub nodes: Vec<Node>,
}

type NodeKey = (Label, Vec<String>);

/// A task to run, with its arguments.
pub type Request = (Label, Vec<String>);

impl Plan {
    /// `words` holds the tasks each word on the command line named: one, or
    /// every match of a pattern.
    pub fn build(ws: &Workspace, words: &[Vec<Request>]) -> Result<Plan> {
        let mut b = Builder { ws, nodes: Vec::new(), index: HashMap::new(), stack: Vec::new() };
        let roots = words
            .iter()
            .map(|word| word.iter().map(|(label, args)| b.visit(label.clone(), args.clone())).collect())
            .collect::<Result<Vec<Vec<usize>>>>()?;
        let mut plan = Plan { nodes: b.nodes };
        // Words run in the order given, unless that would contradict their
        // tasks' own dependencies. A pattern's matches run alongside each other.
        for w in roots.windows(2) {
            for &cur in &w[1] {
                for &prev in &w[0] {
                    if prev != cur && !plan.reaches(prev, cur) && !plan.nodes[cur].after.contains(&prev) {
                        plan.nodes[cur].after.push(prev);
                    }
                }
            }
        }
        Ok(plan)
    }

    /// Does `from` depend (transitively) on `to`, counting ordering edges?
    pub fn reaches(&self, from: usize, to: usize) -> bool {
        self.walk(from, to, true)
    }

    /// Does `from` depend (transitively) on `to` through real deps?
    pub fn depends_on(&self, from: usize, to: usize) -> bool {
        self.walk(from, to, false)
    }

    fn walk(&self, from: usize, to: usize, after: bool) -> bool {
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = vec![from];
        while let Some(n) = stack.pop() {
            if n == to {
                return true;
            }
            if !std::mem::replace(&mut seen[n], true) {
                stack.extend(&self.nodes[n].deps);
                if after {
                    stack.extend(&self.nodes[n].after);
                }
            }
        }
        false
    }
}

struct Builder<'a> {
    ws: &'a Workspace,
    nodes: Vec<Node>,
    index: HashMap<NodeKey, usize>,
    stack: Vec<NodeKey>,
}

impl Builder<'_> {
    fn visit(&mut self, label: Label, args: Vec<String>) -> Result<usize> {
        let key = (label, args);
        if let Some(&i) = self.index.get(&key) {
            return Ok(i);
        }
        if let Some(pos) = self.stack.iter().position(|k| *k == key) {
            let cycle: Vec<String> = self.stack[pos..].iter().chain([&key]).map(|(l, _)| l.short()).collect();
            bail!("dependency cycle: {}", cycle.join(" -> "));
        }
        let task = self.ws.task(&key.0)?;
        self.stack.push(key.clone());
        let mut deps = Vec::with_capacity(task.deps.len());
        for dep in &task.deps {
            let words = shell_words::split(dep).with_context(|| format!("bad dep `{dep}` in {}", key.0))?;
            let Some((first, args)) = words.split_first() else { bail!("empty dep in {}", key.0) };
            let r = label::parse_ref(first, &key.0.pkg).with_context(|| format!("in deps of {}", key.0))?;
            let labels = self
                .ws
                .resolve(&r, &key.0.pkg, Some(&key.0.name), false)
                .with_context(|| format!("in deps of {}", key.0))?;
            for l in labels {
                // `test` depending on `//...:test` means every other package's `test`.
                if matches!(r, TaskRef::Recursive { .. }) && l == key.0 {
                    continue;
                }
                let i = self.visit(l, args.to_vec())?;
                if !deps.contains(&i) {
                    deps.push(i);
                }
            }
        }
        self.stack.pop();
        let idx = self.nodes.len();
        self.nodes.push(Node { label: key.0.clone(), args: key.1.clone(), task, deps, after: Vec::new() });
        self.index.insert(key, idx);
        Ok(idx)
    }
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

    #[test]
    fn deps_are_shared_and_ordered() {
        let (_t, ws) = ws(&[(
            "giant.toml",
            "[workspace]\n[task]\ngen = 'g'\n[task.a]\nrun='a'\ndeps=['gen']\n[task.b]\nrun='b'\ndeps=['gen', ':a']\n",
        )]);
        let plan = Plan::build(&ws, &[vec![(Label::new("".into(), "b"), vec![])]]).unwrap();
        assert_eq!(plan.nodes.len(), 3);
        let names: Vec<_> = plan.nodes.iter().map(|n| n.label.name.as_str()).collect();
        assert_eq!(names, ["gen", "a", "b"]);
        assert_eq!(plan.nodes[2].deps, vec![0, 1]);
    }

    #[test]
    fn cross_package_default_name() {
        let (_t, ws) = ws(&[
            ("giant.toml", "[workspace]\n[task.build]\nrun='x'\ndeps=['//lib']\n"),
            ("lib/giant.toml", "[task]\nbuild = 'y'\n"),
        ]);
        let plan = Plan::build(&ws, &[vec![(Label::new("".into(), "build"), vec![])]]).unwrap();
        assert_eq!(plan.nodes[0].label, Label::new("lib".into(), "build"));
    }

    #[test]
    fn dep_with_args() {
        let (_t, ws) = ws(&[("giant.toml", "[task]\nm = 'x'\n[task.a]\nrun='a'\ndeps=['m up \"two words\"']\n")]);
        let plan = Plan::build(&ws, &[vec![(Label::new("".into(), "a"), vec![])]]).unwrap();
        assert_eq!(plan.nodes[0].args, vec!["up", "two words"]);
    }

    #[test]
    fn cycle_is_reported() {
        let (_t, ws) = ws(&[("giant.toml", "[task.a]\nrun='a'\ndeps=['b']\n[task.b]\nrun='b'\ndeps=['a']\n")]);
        let err = Plan::build(&ws, &[vec![(Label::new("".into(), "a"), vec![])]]).err().unwrap().to_string();
        assert_eq!(err, "dependency cycle: a -> b -> a");
    }

    #[test]
    fn cli_order_is_kept_unless_it_contradicts_deps() {
        let (_t, ws) = ws(&[("giant.toml", "[task]\nclean='c'\nbuild='b'\n[task.test]\nrun='t'\ndeps=['build']\n")]);
        let word =
            |names: &[&str]| -> Vec<Request> { names.iter().map(|n| (Label::new("".into(), *n), vec![])).collect() };
        let plan = Plan::build(&ws, &[word(&["clean"]), word(&["build"])]).unwrap();
        assert_eq!(plan.nodes[1].after, vec![0]);
        // test already depends on build; `build` after `test` would be a cycle.
        let plan = Plan::build(&ws, &[word(&["test"]), word(&["build"])]).unwrap();
        assert!(plan.nodes.iter().all(|n| n.after.is_empty()));
        // The tasks of one word, like a pattern's matches, aren't ordered, but
        // the next word waits for all of them.
        let plan = Plan::build(&ws, &[word(&["clean", "build"]), word(&["test"])]).unwrap();
        let idx = |name: &str| plan.nodes.iter().position(|n| n.label.name == name).unwrap();
        assert!(plan.nodes[idx("clean")].after.is_empty() && plan.nodes[idx("build")].after.is_empty());
        assert!(plan.nodes[idx("test")].after.contains(&idx("clean")));
        // Naming a task twice doesn't order it after itself.
        let plan = Plan::build(&ws, &[word(&["clean"]), word(&["clean"])]).unwrap();
        assert!(plan.nodes[0].after.is_empty());
    }
}
