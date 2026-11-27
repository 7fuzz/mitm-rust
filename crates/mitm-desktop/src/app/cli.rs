//! `mitm --open ssh[:<server>]` starts the app with that panel focused, and connects when a server is named.
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq)]
pub enum OpenRequest {
    Ssh(Option<String>),
}

static REQUEST: Mutex<Option<OpenRequest>> = Mutex::new(None);

pub fn parse(args: impl IntoIterator<Item = String>) -> Option<OpenRequest> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let target = match arg.strip_prefix("--open=") {
            Some(target) => target.to_string(),
            None if arg == "--open" => args.next()?,
            None => continue,
        };
        return parse_target(&target);
    }
    None
}

fn parse_target(target: &str) -> Option<OpenRequest> {
    let (panel, server) = match target.split_once(':') {
        Some((panel, server)) => (panel, Some(server).filter(|s| !s.is_empty()).map(str::to_string)),
        None => (target, None),
    };
    panel.eq_ignore_ascii_case("ssh").then_some(OpenRequest::Ssh(server))
}

pub fn set(request: Option<OpenRequest>) {
    *REQUEST.lock().unwrap() = request;
}

pub fn take() -> Option<OpenRequest> {
    REQUEST.lock().unwrap().take()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Option<OpenRequest> {
        parse(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn open_ssh_with_and_without_a_server() {
        assert_eq!(parse_args(&["--open", "ssh"]), Some(OpenRequest::Ssh(None)));
        assert_eq!(parse_args(&["--open=ssh:web 1"]), Some(OpenRequest::Ssh(Some("web 1".into()))));
        assert_eq!(parse_args(&["--open", "SSH:prod"]), Some(OpenRequest::Ssh(Some("prod".into()))));
        assert_eq!(parse_args(&["--open", "ssh:"]), Some(OpenRequest::Ssh(None)));
    }

    #[test]
    fn unknown_panels_and_missing_values_are_ignored() {
        assert_eq!(parse_args(&[]), None);
        assert_eq!(parse_args(&["--open", "traffic"]), None);
        assert_eq!(parse_args(&["--open"]), None);
        assert_eq!(parse_args(&["--verbose"]), None);
    }
}
