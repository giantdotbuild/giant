//! Shell completion. The scripts ask `giant __complete` for candidates, so
//! task names come from the workspace you're in when you press tab.

use anyhow::{Result, bail};

const BASH: &str = r#"_giant() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    if [ "$COMP_CWORD" -eq 1 ] || [[ "${COMP_WORDS[COMP_CWORD-1]}" == -* && "$COMP_CWORD" -eq 2 ]]; then
        local IFS=$'\n'
        COMPREPLY=($(compgen -W "$(giant __complete 2>/dev/null | cut -f1)" -- "$cur"))
    else
        COMPREPLY=($(compgen -f -- "$cur"))
    fi
}
complete -o default -F _giant giant
"#;

const ZSH: &str = r#"#compdef giant
_giant() {
    if (( CURRENT == 2 )); then
        local -a items
        items=(${(f)"$(giant __complete 2>/dev/null | sed 's/:/\\:/g; s/\t/:/')"})
        _describe 'task' items
    else
        _files
    fi
}
compdef _giant giant
"#;

const NU: &str = r#"def "nu-complete giant" [] {
    ^giant __complete | lines | split column "\t" value description
}

export extern "giant" [
    task?: string@"nu-complete giant"
    ...args: string
]
"#;

const FISH: &str = r#"complete -c giant -f -n '__fish_is_first_arg' -a '(giant __complete 2>/dev/null)'
"#;

pub fn script(shell: &str) -> Result<&'static str> {
    Ok(match shell {
        "bash" => BASH,
        "zsh" => ZSH,
        "fish" => FISH,
        "nu" => NU,
        _ => bail!("unsupported shell `{shell}` (bash, zsh, fish or nu)"),
    })
}
