use std::ffi::OsString;
pub fn classify(tool: &str, args: &[OsString]) -> (&'static str, bool) {
    let mut words = args.iter().map(|x| x.to_str().unwrap_or("")).peekable();
    if tool == "cargo" && words.peek().is_some_and(|s| s.starts_with('+')) {
        words.next();
    }
    if args.iter().filter_map(|x| x.to_str()).any(|x| {
        let (flag, value) = x.split_once('=').unwrap_or((x, "true"));
        matches!(flag, "--watch" | "--watchAll") && !matches!(value, "false" | "0")
    }) {
        return ("watch", false);
    }
    // npm accepts its own flags on either side of run. Never consume
    // arguments after the script name as options of the package manager.
    let mut script = false;
    let op = loop {
        let Some(arg) = words.next() else {
            return ("other", false);
        };
        if matches!(tool, "npm" | "pnpm") && !script && matches!(arg, "run" | "run-script") {
            script = true;
            continue;
        }
        if !arg.starts_with('-') {
            break arg;
        }
        let (flag, inline) = arg.split_once('=').map_or((arg, false), |(k, _)| (k, true));
        let takes_value = match tool {
            "cargo" => matches!(flag, "-C" | "--config" | "--color"),
            "go" => flag == "-C",
            "golangci-lint" => matches!(flag, "-c" | "--config"),
            "npm" | "pnpm" => {
                matches!(
                    flag,
                    "--prefix" | "--filter" | "--dir" | "--workspace" | "-C"
                ) || (tool == "npm" && flag == "-w")
            }
            _ => false,
        };
        if takes_value {
            if !inline {
                words.next();
            }
        } else if !matches!(
            (tool, arg),
            (
                "cargo",
                "--quiet" | "-q" | "-v" | "-vv" | "--locked" | "--offline" | "--frozen"
            ) | (
                "npm" | "pnpm",
                "--silent"
                    | "-s"
                    | "--workspaces"
                    | "--if-present"
                    | "--recursive"
                    | "-r"
                    | "-w"
                    | "--workspace-root"
            )
        ) {
            return ("other", false);
        }
    };
    match tool {
        "cargo" => match op {
            "build" | "b" => ("build", true),
            "check" | "c" => ("check", true),
            "test" | "t" => ("test", true),
            "install" => ("install", true),
            "clippy" => ("clippy", true),
            "bench" => ("bench", true),
            _ => ("other", false),
        },
        "go" => match op {
            "build" => ("build", true),
            "test" => ("test", true),
            "install" => ("install", true),
            "vet" => ("vet", true),
            _ => ("other", false),
        },
        "golangci-lint" if op == "run" => ("run", true),
        "npm" | "pnpm" => match op {
            "build" => ("build", true),
            "lint" => ("lint", true),
            "typecheck" => ("typecheck", true),
            "ci" => ("ci", true),
            "install" | "i" => ("install", true),
            "test" | "t" => ("test", false),
            _ => ("other", false),
        },
        _ => ("other", false),
    }
}

#[cfg(test)]
mod tests {
    use super::classify;
    #[test]
    fn tool_options_and_watch() {
        for (tool, words, expected) in [
            ("cargo", "+stable --locked test", ("test", true)),
            ("go", "-C repo test ./...", ("test", true)),
            ("npm", "--workspace ui run build", ("build", true)),
            ("pnpm", "run build --watch", ("watch", false)),
            ("npm", "run build:prod", ("other", false)),
        ] {
            let args = words.split_whitespace().map(Into::into).collect::<Vec<_>>();
            assert_eq!(classify(tool, &args), expected);
        }
    }
}
