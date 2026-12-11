//! Strict check for the read-only mode: a command passes only if every part of it is a known
//! inspection command that cannot write, execute something else or reach a secret by name.

const COMMANDS: &[&str] = &[
    "ls", "cat", "head", "tail", "grep", "zgrep", "zcat", "wc", "sort", "uniq", "cut", "tr", "stat", "file", "date", "who", "w", "last",
    "uname", "id", "df", "du", "free", "uptime", "hostname", "readlink", "strings", "sha256sum", "md5sum", "ps", "pgrep", "ss", "awk",
    "gawk", "find", "ausearch", "aureport", "journalctl", "crontab", "systemctl", "docker", "git", "curl", "iptables", "ip6tables", "cscli", "ssh-keygen",
];

const SECRET_NAMES: &[&str] = &[
    ".env", "shadow", "id_rsa", "id_ecdsa", "id_dsa", ".pem", ".key", ".p12", ".pfx", ".netrc", ".git-credentials", ".aws", ".mc/config",
    "sentinel.conf", "secret", "credential", "token", "passwd-", "known_hosts.old",
];

const FIND_WRITES: &[&str] = &["-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls"];
const AWK_PROGRAM: &[&str] = &["system", "getline", ">", "|", "ENVIRON", "@include"];
const AWK_FLAGS: &[&str] = &["-i", "--include", "-f", "--file", "-E"];
const SYSTEMCTL: &[&str] = &["status", "is-active", "is-enabled", "is-failed", "list-units", "list-unit-files", "list-timers", "show", "cat"];
const DOCKER: &[&str] = &["ps", "logs", "inspect", "images", "top", "stats", "version", "info"];
const DOCKER_GROUPS: &[(&str, &[&str])] = &[
    ("compose", &["ps", "logs", "ls", "top", "images"]),
    ("container", &["ls", "ps", "inspect", "logs", "top", "stats"]),
    ("image", &["ls", "inspect", "history"]),
    ("network", &["ls", "inspect"]),
    ("volume", &["ls", "inspect"]),
    ("system", &["df"]),
];
const GIT: &[&str] = &[
    "status", "log", "diff", "show", "blame", "describe", "shortlog", "rev-parse", "rev-list", "ls-files", "ls-tree", "cat-file", "grep",
    "whatchanged", "merge-base", "name-rev", "count-objects", "diff-tree", "diff-files", "diff-index", "for-each-ref", "show-ref", "check-ignore",
];
const GIT_WRITES: &[&str] = &["--output", "--ext-diff", "-O", "--open-files-in-pager", "--no-index"];
const GIT_BRANCH: &[&str] = &["-a", "-r", "-v", "-vv", "--list", "--all", "--remotes", "--show-current", "--verbose"];
const GIT_TAG: &[&str] = &["-l", "--list", "-n"];
const CURL_FLAGS: &[&str] = &[
    "--output", "--remote-name", "--remote-name-all", "--remote-header-name", "--data", "--data-raw", "--data-binary", "--data-urlencode",
    "--data-ascii", "--json", "--form", "--form-string", "--upload-file", "--config", "--dump-header", "--cookie-jar", "--trace", "--trace-ascii",
    "--stderr", "--libcurl", "--create-dirs", "--output-dir", "--netrc", "--netrc-file", "--next", "--proxy-header", "--hsts", "--alt-svc",
];
const CURL_SHORT_WRITES: &str = "oOdFTKDcJ";
const IPTABLES_WRITES: &[&str] = &["-A", "-I", "-D", "-F", "-X", "-P", "-R", "-N", "-Z", "-E", "--append", "--insert", "--delete", "--flush"];

pub fn check(command: &str) -> Result<(), String> {
    check_with(command, &[])
}

/// An allowlisted segment is one that starts with all the words of an entry, exactly as the agent writes it (so `sudo` must be in the entry).
pub fn check_with(command: &str, allowlist: &[String]) -> Result<(), String> {
    let segments = split(command)?;
    for tokens in &segments {
        if allowlist.iter().any(|entry| starts_with_words(tokens, entry)) {
            continue;
        }
        check_segment(tokens)?;
    }
    Ok(())
}

fn starts_with_words(tokens: &[String], entry: &str) -> bool {
    let words: Vec<&str> = entry.split_whitespace().collect();
    !words.is_empty() && tokens.len() >= words.len() && tokens.iter().zip(&words).all(|(token, word)| token == word)
}

fn split(command: &str) -> Result<Vec<Vec<String>>, String> {
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    let mut word = String::new();
    let mut in_word = false;
    let (mut single, mut double, mut last_pipe) = (false, false, false);
    for ch in command.chars() {
        if single {
            if ch == '\'' {
                single = false;
            } else {
                word.push(ch);
            }
            continue;
        }
        if double {
            match ch {
                '"' => double = false,
                '$' | '`' | '\\' | '!' => return Err(format!("'{ch}' is not allowed in read-only mode")),
                _ => word.push(ch),
            }
            continue;
        }
        match ch {
            '\'' => {
                single = true;
                in_word = true;
                last_pipe = false;
            }
            '"' => {
                double = true;
                in_word = true;
                last_pipe = false;
            }
            ' ' | '\t' => {
                if in_word {
                    segments.last_mut().unwrap().push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '|' => {
                if last_pipe {
                    return Err("'||' is not allowed in read-only mode".into());
                }
                if in_word {
                    segments.last_mut().unwrap().push(std::mem::take(&mut word));
                    in_word = false;
                }
                if segments.last().unwrap().is_empty() {
                    return Err("Empty command in pipeline".into());
                }
                segments.push(Vec::new());
                last_pipe = true;
            }
            ';' | '&' | '`' | '$' | '>' | '<' | '\n' | '\r' | '\\' | '(' | ')' | '{' | '}' | '!' => {
                return Err(format!("'{}' is not allowed in read-only mode", ch.escape_default()));
            }
            _ => {
                word.push(ch);
                in_word = true;
                last_pipe = false;
            }
        }
    }
    if single || double {
        return Err("Unterminated quote".into());
    }
    if in_word {
        segments.last_mut().unwrap().push(word);
    }
    if segments.iter().any(Vec::is_empty) {
        return Err("Empty command in pipeline".into());
    }
    Ok(segments)
}

fn check_segment(tokens: &[String]) -> Result<(), String> {
    let mut rest = tokens;
    if rest.first().map(String::as_str) == Some("sudo") {
        rest = &rest[1..];
        if rest.first().map(String::as_str) == Some("-n") {
            rest = &rest[1..];
        }
    }
    let Some(name) = rest.first() else { return Err("Nothing to run after sudo".into()) };
    if !COMMANDS.contains(&name.as_str()) {
        return Err(format!("'{name}' is not in the read-only command list"));
    }
    let args = &rest[1..];
    for arg in args {
        reject_secret(arg)?;
    }
    command_rules(name, args)
}

fn reject_secret(arg: &str) -> Result<(), String> {
    let lower = arg.to_lowercase();
    if lower.contains("id_ed25519") && !lower.ends_with(".pub") {
        return Err(format!("'{arg}' looks like a secret"));
    }
    match SECRET_NAMES.iter().find(|name| lower.contains(*name)) {
        Some(_) => Err(format!("'{arg}' looks like a secret")),
        None => Ok(()),
    }
}

fn first_word(args: &[String]) -> Option<&str> {
    args.iter().map(String::as_str).find(|a| !a.starts_with('-'))
}

fn command_rules(name: &str, args: &[String]) -> Result<(), String> {
    let any = |list: &[&str]| args.iter().any(|a| list.contains(&a.as_str()));
    let bad = |what: &str| Err(format!("'{name}' with {what} is not allowed in read-only mode"));
    match name {
        "find" if any(FIND_WRITES) => bad("that option"),
        "awk" | "gawk" if any(AWK_FLAGS) || args.iter().any(|a| AWK_PROGRAM.iter().any(|e| a.contains(e))) => bad("that program"),
        "sort" if args.iter().any(|a| a == "-o" || a.starts_with("--output") || a.starts_with("--compress-program")) => bad("an output file"),
        "journalctl" if args.iter().any(|a| a.starts_with("--vacuum") || a == "--rotate" || a == "--flush" || a == "--sync") => bad("that option"),
        "crontab" if args.len() != 1 || args[0] != "-l" => bad("anything but -l"),
        "systemctl" if !first_word(args).is_some_and(|w| SYSTEMCTL.contains(&w)) => bad("that action"),
        "docker" if !docker_is_read(args) => bad("that action"),
        "git" => git_rules(args).or_else(|why| bad(&why)),
        "curl" => curl_rules(args).or_else(|why| bad(&why)),
        "iptables" | "ip6tables" if any(IPTABLES_WRITES) || !args.iter().any(|a| a.starts_with("-L") || a.starts_with("-S") || a.contains("nL") || a.contains("vL")) => bad("that action"),
        "ss" if args.iter().any(|a| a == "-K" || a == "--kill") => bad("-K"),
        "cscli" if !(matches!(args.first().map(String::as_str), Some("alerts" | "decisions")) && args.get(1).map(String::as_str) == Some("list")) => bad("that action"),
        "ssh-keygen" if !args.iter().any(|a| a == "-l" || a == "-lf") => bad("anything but -l"),
        _ => Ok(()),
    }
}

fn docker_is_read(args: &[String]) -> bool {
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    match words.as_slice() {
        [] => false,
        [first, ..] if DOCKER.contains(first) => true,
        [group, action, ..] => DOCKER_GROUPS.iter().any(|(name, actions)| name == group && actions.contains(action)),
        _ => false,
    }
}

fn git_rules(args: &[String]) -> Result<(), String> {
    let mut rest = args;
    if rest.first().map(String::as_str) == Some("--no-pager") {
        rest = &rest[1..];
    }
    let Some(sub) = rest.first().map(String::as_str).filter(|s| !s.starts_with('-')) else { return Err("a global option or no subcommand".into()) };
    let flags = &rest[1..];
    if flags.iter().any(|a| GIT_WRITES.iter().any(|w| a == w || a.starts_with(&format!("{w}=")))) {
        return Err("that option".into());
    }
    let only = |allowed: &[&str]| flags.iter().all(|a| allowed.contains(&a.as_str()));
    let ok = match sub {
        _ if GIT.contains(&sub) => true,
        "branch" => only(GIT_BRANCH),
        "tag" => only(GIT_TAG),
        "remote" => only(&["-v", "--verbose"]) || matches!(flags.first().map(String::as_str), Some("show" | "get-url")),
        "stash" => flags.first().map(String::as_str) == Some("list"),
        "reflog" => flags.is_empty() || flags.first().map(String::as_str) == Some("show"),
        _ => false,
    };
    if ok { Ok(()) } else { Err(format!("'git {sub}' as written")) }
}

fn curl_rules(args: &[String]) -> Result<(), String> {
    let mut previous_is_method = false;
    for arg in args {
        if previous_is_method {
            previous_is_method = false;
            if !matches!(arg.to_uppercase().as_str(), "GET" | "HEAD") {
                return Err("a method other than GET or HEAD".into());
            }
            continue;
        }
        let lower = arg.to_lowercase();
        if lower.contains("file://") || arg.starts_with('@') {
            return Err("a local file".into());
        }
        match arg.as_str() {
            "-X" | "--request" => previous_is_method = true,
            _ if arg.starts_with("--") => {
                let name = arg.split('=').next().unwrap_or(arg);
                if CURL_FLAGS.contains(&name) {
                    return Err("that option".into());
                }
                if name == "--request" {
                    return Err("an inline method".into());
                }
            }
            _ if arg.starts_with('-') && arg.len() > 1 => {
                if arg.chars().skip(1).any(|c| CURL_SHORT_WRITES.contains(c) || c == 'X') {
                    return Err("that option".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{check, check_with};

    #[test]
    fn plain_inspection_passes() {
        for ok in [
            "ls -la /tmp",
            "sudo -n ausearch --input-logs -k www_exec -ts today -i | grep -a SYSCALL | head -20",
            "awk '{print $1}' /var/log/nginx/access.log | sort | uniq -c | sort -rn | head",
            "cat /root/.ssh/id_ed25519.pub",
            "crontab -l",
            "systemctl status ssh",
            "iptables -S",
            "docker ps",
            "cscli decisions list",
            "grep -a \"Accepted publickey\" /var/log/auth.log",
            "find /tmp -mmin -30 -type f",
            "git status",
            "git --no-pager log --oneline -20 | head",
            "git diff HEAD~1 --stat",
            "git branch -a",
            "git remote -v",
            "git stash list",
            "docker compose ps",
            "docker network ls",
            "curl -sS https://example.com/health",
            "curl -I -L https://example.com",
            "curl -X GET https://example.com",
            "grep -rn TODO src | wc -l",
        ] {
            assert_eq!(check(ok), Ok(()), "{ok}");
        }
    }

    #[test]
    fn anything_that_writes_or_chains_is_rejected() {
        for bad in [
            "ls; rm -rf /",
            "ls && id",
            "ls || id",
            "ls > out",
            "ls < in",
            "echo hi",
            "echo $(id)",
            "ls `id`",
            "ls \"$HOME\"",
            "find / -delete",
            "find / -exec id {} +",
            "sort -o f file",
            "awk 'BEGIN{system(\"id\")}'",
            "awk '{print > \"f\"}' x",
            "crontab -e",
            "systemctl restart ssh",
            "docker rm x",
            "iptables -F",
            "iptables -A INPUT -j DROP",
            "ss -K",
            "bash -c id",
            "/bin/ls",
            "./run",
            "FOO=1 ls",
            "sudo -u bob ls",
            "sudo",
            "ls |",
            "| ls",
            "cat 'unterminated",
            "ls\nid",
            "cscli decisions delete --all",
            "git push",
            "git pull",
            "git checkout main",
            "git branch newbranch",
            "git branch -D old",
            "git tag v1",
            "git stash",
            "git reflog expire --all",
            "git -c core.pager=sh log",
            "git log --output=out.txt",
            "git grep -O sh x",
            "docker compose up",
            "docker network rm x",
            "docker -H tcp://host ps",
            "curl -o out https://x",
            "curl -sSo out https://x",
            "curl -d a=b https://x",
            "curl -X POST https://x",
            "curl --request=DELETE https://x",
            "curl --data-binary @f https://x",
            "curl -T f https://x",
            "curl -K cfg",
            "curl file:///etc/passwd",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn allowlisted_commands_pass_as_whole_words_but_still_cannot_chain() {
        let allow = vec!["systemctl restart nginx".to_string(), "git pull".to_string()];
        assert_eq!(check_with("systemctl restart nginx", &allow), Ok(()));
        assert_eq!(check_with("git pull --ff-only | tail -3", &allow), Ok(()));
        assert!(check_with("systemctl restart nginx2", &allow).is_err());
        assert!(check_with("systemctl restart", &allow).is_err());
        assert!(check_with("sudo systemctl restart nginx", &allow).is_err());
        assert!(check_with("git pull; rm -rf /", &allow).is_err());
        assert!(check_with("git push", &allow).is_err());
    }

    #[test]
    fn secret_looking_paths_are_rejected() {
        for bad in ["cat /var/www/app/.env", "cat /etc/shadow", "cat /root/.ssh/id_ed25519", "cat /root/.ssh/id_rsa", "cat server.key", "cat /root/.mc/config.json", "grep x /etc/sentinel-guard/sentinel.conf"] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn single_quotes_keep_shell_characters_literal() {
        assert_eq!(check("grep -a 'a;b' file"), Ok(()));
        assert!(check("grep -a \"a;b\" file").is_ok());
        assert!(check("grep -a a;b file").is_err());
    }
}
