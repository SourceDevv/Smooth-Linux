//! The `Exec=` line of a .desktop file as an argument list, and the choice of its new-window action.

/// What the field codes of an entry stand for.
#[derive(Default)]
pub struct Fields<'a> {
    pub name: &'a str,
    pub icon: &'a str,
    pub file: &'a str,
}

/// Split a line as the Desktop Entry spec says; `None` when it is broken or empty. No shell is
/// involved, so nothing in it is expanded.
pub fn parse(line: &str, fields: &Fields) -> Option<Vec<String>> {
    // The general escapes of a string value come first, then the quoting rules.
    let mut text = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            text.push(c);
            continue;
        }
        match chars.next()? {
            's' => text.push(' '),
            'n' => text.push('\n'),
            't' => text.push('\t'),
            'r' => text.push('\r'),
            '\\' => text.push('\\'),
            other => text.extend(['\\', other]),
        }
    }

    let mut args = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let mut arg = String::new();
        // A quoted argument stays even when empty; one made only of dropped codes does not.
        let mut keep = false;
        while let Some(c) = chars.next_if(|c| !c.is_ascii_whitespace()) {
            match c {
                '"' => {
                    keep = true;
                    loop {
                        match chars.next()? {
                            '"' => break,
                            '\\' => {
                                let next = chars.next()?;
                                if !matches!(next, '"' | '`' | '$' | '\\') {
                                    arg.push('\\');
                                }
                                arg.push(next);
                            }
                            other => arg.push(other),
                        }
                    }
                }
                '%' => match chars.next()? {
                    '%' => arg.push('%'),
                    'c' => arg.push_str(fields.name),
                    'k' => arg.push_str(fields.file),
                    'i' if !fields.icon.is_empty() => {
                        args.push("--icon".to_string());
                        arg.push_str(fields.icon);
                    }
                    // %f %F %u %U and the deprecated ones: there are no files to pass.
                    _ => {}
                },
                other => arg.push(other),
            }
        }
        if keep || !arg.is_empty() {
            args.push(arg);
        }
    }
    args.first().is_some_and(|program| !program.is_empty()).then_some(args)
}

/// The action of an `Actions=` list that opens another window.
pub fn new_window_action(actions: &str) -> Option<&str> {
    let plain = |id: &str| id.to_ascii_lowercase().replace(['-', '_', '.'], "");
    let ids = || actions.split(';').filter(|id| !id.is_empty());
    let exact = ids().find(|id| matches!(plain(id).as_str(), "newwindow" | "newemptywindow"));
    exact.or_else(|| {
        ids().find(|id| {
            let id = plain(id);
            id.contains("newwindow") && !id.contains("private") && !id.contains("incognito")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Option<Vec<String>> {
        parse(line, &Fields { name: "My App", icon: "my-icon", file: "/a/b.desktop" })
    }

    #[test]
    fn splits_quotes_and_escapes_like_the_spec() {
        assert_eq!(args("/usr/bin/app --new-window %U").unwrap(), ["/usr/bin/app", "--new-window"]);
        assert_eq!(args(r#""/opt/My App/run" "a b" "c""#).unwrap(), ["/opt/My App/run", "a b", "c"]);
        // Written in the file as \\" : the string escape gives \" , the quoting rule gives " .
        assert_eq!(args(r#"app "say \\"hi\\" \\$x \\\\" x\sy"#).unwrap(), ["app", r#"say "hi" $x \"#, "x", "y"]);
        assert_eq!(args("app 100%% %i %c %k %f").unwrap(), ["app", "100%", "--icon", "my-icon", "My App", "/a/b.desktop"]);
        assert_eq!(args("app --file=%f --name=%c").unwrap(), ["app", "--file=", "--name=My App"]);
        assert_eq!(args(r#"app "" ; rm -rf $HOME"#).unwrap(), ["app", "", ";", "rm", "-rf", "$HOME"]);
        assert_eq!(args(r#"app "open"#), None);
        assert_eq!(args("  "), None);
        assert_eq!(args("%U"), None);
    }

    #[test]
    fn finds_the_new_window_action() {
        for id in ["new-window", "new-empty-window", "NewWindow", "org.x.new_window"] {
            assert_eq!(new_window_action(&format!("new-private-window;{id};")), Some(id));
        }
        assert_eq!(new_window_action("new-private-window;Store;Library;new-document;"), None);
        assert_eq!(new_window_action(""), None);
    }
}
