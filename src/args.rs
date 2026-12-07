//! Task arguments.
//!
//! `args = ["env", "region=eu", "*rest"]` declares a required parameter, one
//! with a default, and a variadic tail (`+rest` requires at least one). Values
//! are substituted into the command as `{{env}}` (shell-quoted) and are also
//! passed as positional parameters, so `$1` and `$@` work in the script.

use crate::config::Step;
use anyhow::{Result, bail};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Required(String),
    Default(String, String),
    /// Variadic; `bool` is "at least one".
    Rest(String, bool),
}

impl Param {
    pub fn name(&self) -> &str {
        match self {
            Param::Required(n) | Param::Default(n, _) | Param::Rest(n, _) => n,
        }
    }
}

fn is_name(s: &str) -> bool {
    s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

pub fn parse_spec(spec: &[String]) -> Result<Vec<Param>> {
    let mut out = Vec::with_capacity(spec.len());
    for (i, s) in spec.iter().enumerate() {
        let p = if let Some(n) = s.strip_prefix('*') {
            Param::Rest(n.to_string(), false)
        } else if let Some(n) = s.strip_prefix('+') {
            Param::Rest(n.to_string(), true)
        } else if let Some((n, d)) = s.split_once('=') {
            Param::Default(n.to_string(), d.to_string())
        } else {
            Param::Required(s.clone())
        };
        let name = p.name();
        if name.is_empty() || !is_name(name) {
            bail!("bad argument name in `{s}`");
        }
        if out.iter().any(|q: &Param| q.name() == name) {
            bail!("argument `{name}` is listed twice");
        }
        if matches!(p, Param::Rest(..)) && i + 1 != spec.len() {
            bail!("variadic argument `{s}` must come last");
        }
        if matches!(p, Param::Required(_)) && out.iter().any(|q| matches!(q, Param::Default(..))) {
            bail!("required argument `{s}` can't follow one with a default");
        }
        out.push(p);
    }
    Ok(out)
}

/// Every value of an argument with `choices` must be one of them.
pub fn check_choices(bound: &[(String, Vec<String>)], choices: &BTreeMap<String, Vec<String>>) -> Result<()> {
    for (name, allowed) in choices {
        let Some((_, values)) = bound.iter().find(|(n, _)| n == name) else {
            bail!("`choices` names `{name}`, which isn't in `args`");
        };
        if let Some(bad) = values.iter().find(|v| !allowed.contains(v)) {
            bail!("`{bad}` isn't a valid `{name}`; pick one of {}", allowed.join(", "));
        }
    }
    Ok(())
}

/// How many of `words` a task with these params takes from the command line.
pub fn takes(params: &[Param], available: usize) -> usize {
    match params.last() {
        Some(Param::Rest(..)) => available,
        _ => params.len().min(available),
    }
}

/// Bind given values to parameters. Returns one entry per parameter.
pub fn bind(params: &[Param], given: &[String]) -> Result<Vec<(String, Vec<String>)>> {
    let mut out = Vec::with_capacity(params.len());
    let mut it = given.iter();
    for p in params {
        match p {
            Param::Required(n) => match it.next() {
                Some(v) => out.push((n.clone(), vec![v.clone()])),
                None => bail!("missing argument `{n}`\n  usage: {}", usage(params)),
            },
            Param::Default(n, d) => out.push((n.clone(), vec![it.next().unwrap_or(d).clone()])),
            Param::Rest(n, at_least_one) => {
                let rest: Vec<String> = it.by_ref().cloned().collect();
                if *at_least_one && rest.is_empty() {
                    bail!("missing argument `{n}`\n  usage: {}", usage(params));
                }
                out.push((n.clone(), rest));
            }
        }
    }
    if let Some(extra) = it.next() {
        bail!("unexpected argument `{extra}`\n  usage: {}", usage(params));
    }
    Ok(out)
}

pub fn usage(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| match p {
            Param::Required(n) => format!("<{n}>"),
            Param::Default(n, d) => format!("[{n}={d}]"),
            Param::Rest(n, false) => format!("[{n}...]"),
            Param::Rest(n, true) => format!("<{n}>..."),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replace `{{name}}` in a step. Unknown names are an error, so typos surface.
/// Shell steps get values shell-quoted. In an argument list, an element that
/// is just `{{name}}` becomes one element per value; elsewhere values are
/// inserted as they are.
pub fn substitute_step(step: &Step, vars: &[(String, Vec<String>)], raw: &[(&str, String)]) -> Result<Step> {
    Ok(match step {
        Step::Shell(s) => Step::Shell(substitute(s, vars, raw, true)?),
        Step::Argv(argv) => Step::Argv(substitute_list(argv, vars, raw)?),
    })
}

/// Substitutes each item; an item that is just `{{name}}` becomes one item per value.
pub fn substitute_list(argv: &[String], vars: &[(String, Vec<String>)], raw: &[(&str, String)]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(argv.len());
    for a in argv {
        let whole = a.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")).map(str::trim);
        match whole.and_then(|n| vars.iter().find(|(v, _)| v == n)) {
            Some((_, vals)) => out.extend(vals.iter().cloned()),
            None => out.push(substitute(a, vars, raw, false)?),
        }
    }
    Ok(out)
}

pub fn substitute(text: &str, vars: &[(String, Vec<String>)], raw: &[(&str, String)], quote: bool) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut quotes = Quotes::None;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        quotes = quotes.after(&rest[..start]);
        let context = if quote { quotes } else { Quotes::None };
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let name = after[..end].trim();
        if let Some((_, vals)) = vars.iter().find(|(n, _)| n == name) {
            out.push_str(&match context {
                Quotes::None if quote => shell_words::join(vals),
                _ => context.escape(&vals.join(" ")),
            });
        } else if let Some((_, v)) = raw.iter().find(|(n, _)| *n == name) {
            out.push_str(&match context {
                Quotes::None if quote => shell_words::quote(v).into_owned(),
                _ => context.escape(v),
            });
        } else if is_name(name) {
            bail!("unknown variable `{{{{{name}}}}}`");
        } else {
            // Not ours (Go/Helm templates and the like): leave it alone.
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Which quotes a shell script is inside, so far.
#[derive(Clone, Copy, PartialEq)]
enum Quotes {
    None,
    Single,
    Double,
}

impl Quotes {
    fn after(mut self, text: &str) -> Quotes {
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            self = match (self, c) {
                (Quotes::Single, '\'') => Quotes::None,
                (Quotes::Single, _) => self,
                (_, '\\') => {
                    chars.next();
                    self
                }
                (Quotes::None, '\'') => Quotes::Single,
                (Quotes::None, '"') => Quotes::Double,
                (Quotes::Double, '"') => Quotes::None,
                _ => self,
            };
        }
        self
    }

    /// A value made literal inside these quotes (unquoted: as is).
    fn escape(self, v: &str) -> String {
        match self {
            Quotes::None => v.to_string(),
            Quotes::Single => v.replace('\'', r"'\''"),
            Quotes::Double => v.chars().fold(String::with_capacity(v.len()), |mut s, c| {
                if matches!(c, '$' | '`' | '\\' | '"') {
                    s.push('\\');
                }
                s.push(c);
                s
            }),
        }
    }
}

/// Does a script refer to its positional parameters (`$1`, `${2}`, `$@`, `$*`, `$#`)?
pub fn uses_positional(script: &str) -> bool {
    let is_param = |c: u8| c.is_ascii_digit() || matches!(c, b'@' | b'*' | b'#');
    let b = script.as_bytes();
    (0..b.len()).any(|i| {
        let escaped = i > 0 && b[i - 1] == b'$';
        if b[i] != b'$' || escaped {
            return false;
        }
        match b.get(i + 1) {
            // `${#}` is the count, but `${#VAR}` is a length.
            Some(b'{') => match b.get(i + 2) {
                Some(b'#') => b.get(i + 3) == Some(&b'}'),
                Some(&c) => is_param(c),
                None => false,
            },
            Some(&c) => is_param(c),
            None => false,
        }
    })
}

/// Expand `$VAR`, `${VAR}` and `${VAR:-default}` in a config env value.
/// `$$` is a literal `$`. Unset variables expand to the empty string.
pub fn expand_env(value: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(braced) = after.strip_prefix('{') {
            let Some(end) = braced.find('}') else {
                out.push_str(&rest[pos..]);
                return out;
            };
            let inner = &braced[..end];
            match inner.split_once(":-") {
                Some((name, default)) => match lookup(name).filter(|v| !v.is_empty()) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(default),
                },
                None => out.push_str(&lookup(inner).unwrap_or_default()),
            }
            rest = &braced[end + 1..];
        } else if after.starts_with(|c: char| is_name(c) && !c.is_ascii_digit()) {
            let end = after.find(|c: char| !is_name(c)).unwrap_or(after.len());
            out.push_str(&lookup(&after[..end]).unwrap_or_default());
            rest = &after[end..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parse_and_bind() {
        let p = parse_spec(&s(&["env", "region=eu", "*rest"])).unwrap();
        assert_eq!(takes(&p, 5), 5);
        let b = bind(&p, &s(&["prod"])).unwrap();
        assert_eq!(b[1], ("region".into(), s(&["eu"])));
        assert!(b[2].1.is_empty());
        let b = bind(&p, &s(&["prod", "us", "a", "b"])).unwrap();
        assert_eq!(b[2].1, s(&["a", "b"]));
        assert!(bind(&p, &[]).unwrap_err().to_string().contains("missing argument `env`"));
    }

    #[test]
    fn fixed_params_take_at_most_their_count() {
        let p = parse_spec(&s(&["a", "b=1"])).unwrap();
        assert_eq!(takes(&p, 5), 2);
        assert_eq!(takes(&p, 1), 1);
        assert!(bind(&p, &s(&["x", "y", "z"])).is_err());
    }

    #[test]
    fn one_or_more() {
        let p = parse_spec(&s(&["+files"])).unwrap();
        assert!(bind(&p, &[]).is_err());
        assert_eq!(usage(&p), "<files>...");
    }

    #[test]
    fn spec_errors() {
        assert!(parse_spec(&s(&["*a", "b"])).is_err());
        assert!(parse_spec(&s(&["a=1", "b"])).is_err());
        assert!(parse_spec(&s(&["a b"])).is_err());
        assert!(parse_spec(&s(&["a", "a=1"])).is_err());
    }

    #[test]
    fn substitution_quotes() {
        let vars = vec![("msg".to_string(), s(&["hello world"])), ("files".to_string(), s(&["a", "b c"]))];
        let raw = [("dir", "/x y".to_string())];
        assert_eq!(
            substitute("echo {{msg}} {{ files }} {{dir}}", &vars, &raw, true).unwrap(),
            "echo 'hello world' a 'b c' '/x y'"
        );
        assert!(substitute("{{nope}}", &vars, &raw, true).is_err());
        assert_eq!(substitute("tpl '{{ .Name }}'", &vars, &raw, true).unwrap(), "tpl '{{ .Name }}'");
        assert_eq!(substitute("awk '{print}' {{", &vars, &raw, true).unwrap(), "awk '{print}' {{");
    }

    #[test]
    fn values_stay_literal_in_any_quotes() {
        let evil = r#"$(echo PWNED) `echo PWNED` "q" \ 's' $HOME"#;
        let vars = vec![("v".to_string(), s(&[evil]))];
        for (script, want) in [
            ("printf %s {{v}}", evil.to_string()),
            (r#"printf %s "<{{v}}>""#, format!("<{evil}>")),
            ("printf %s '<{{v}}>'", format!("<{evil}>")),
            (r#"printf %s "\"" {{v}}"#, format!("\"{evil}")),
            (r#"printf %s "it's" "{{v}}""#, format!("it's{evil}")),
        ] {
            let script = substitute(script, &vars, &[], true).unwrap();
            let out = std::process::Command::new("sh").args(["-c", &script]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{script}");
        }
    }

    fn lookup(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/me".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn argv_steps() {
        let vars = vec![("files".to_string(), vec!["a b".to_string(), "c".to_string()])];
        let raw = [("dir", "/my dir".to_string())];
        let argv = |v: &[&str]| Step::Argv(v.iter().map(ToString::to_string).collect());
        let step = argv(&["wc", "{{files}}", "--dir={{dir}}", "x{{files}}"]);
        assert_eq!(substitute_step(&step, &vars, &raw).unwrap(), argv(&["wc", "a b", "c", "--dir=/my dir", "xa b c"]));
        // Shell steps keep their cache key: they serialize as plain strings.
        assert_eq!(serde_json::to_string(&Step::Shell("make".into())).unwrap(), "\"make\"");
    }

    #[test]
    fn positional_detection() {
        for s in ["echo $1", "f \"$@\"", "echo ${2}", "echo $*", "[ $# -gt 0 ]", "x ${1:-d}", "n=${#}"] {
            assert!(uses_positional(s), "{s}");
        }
        for s in ["cargo test", "echo $HOME", "echo $$1", "price 5$", "echo ${#HOME}"] {
            assert!(!uses_positional(s), "{s}");
        }
    }

    #[test]
    fn expands_env() {
        assert_eq!(expand_env("$HOME/bin:${HOME}/x", lookup), "/home/me/bin:/home/me/x");
        assert_eq!(expand_env("${NOPE:-fallback} ${EMPTY:-d} ${HOME:-d}", lookup), "fallback d /home/me");
        assert_eq!(expand_env("$NOPE|$$HOME|$1|cost: 5$", lookup), "|$HOME|$1|cost: 5$");
        assert_eq!(expand_env("${unterminated", lookup), "${unterminated");
    }
}
