//! The production variables are flags of the binary too: `--renderer` and `ATRIA_RENDERER`,
//! `--input-method` and `ATRIA_INPUT_METHOD`.

// a test module: clippy.toml's allowances for tests cover it and its helpers
#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    const LINT: &str = "transform-not-drawn";

    fn config() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/configs/lint-transform-not-drawn")
    }

    /// The binary with no variable of the shell's and no display, so it never reaches a session.
    fn atria(args: &[&str], env: &[(&str, &str)]) -> Output {
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-env-home");
        std::fs::create_dir_all(&home).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_atria"));
        command
            .args(args)
            .env_remove("ATRIA_RENDERER")
            .env_remove("ATRIA_INPUT_METHOD")
            .env_remove("WAYLAND_DISPLAY")
            .env("XDG_RUNTIME_DIR", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("HOME", &home)
            .envs(env.iter().copied());
        command.output().unwrap()
    }

    fn check(extra: &[&str], env: &[(&str, &str)]) -> Output {
        let config = config();
        let mut args = vec!["check", "--config", config.to_str().unwrap()];
        args.extend_from_slice(extra);
        atria(&args, env)
    }

    fn stderr(output: &Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// Whether the config's lint is reported, on stderr for `check`, on stdout for `report`.
    fn lints(output: &Output) -> bool {
        let text = format!(
            "{}{}",
            stderr(output),
            String::from_utf8_lossy(&output.stdout)
        );
        text.contains(LINT)
    }

    /// A run that parsed: it exits 0 and lists no lint.
    fn clean(output: &Output) -> bool {
        output.status.success() && !lints(output)
    }

    fn refused(output: &Output) -> bool {
        let text = stderr(output);
        output.status.code() == Some(2)
            && (text.contains("invalid value") || text.contains("isn't one of"))
    }

    fn report(extra: &[&str], env: &[(&str, &str)]) -> Output {
        let config = config();
        let mut args = vec!["report", "--config", config.to_str().unwrap()];
        args.extend_from_slice(extra);
        atria(&args, env)
    }

    #[test]
    fn neither_flag_nor_variable_is_software() {
        assert!(lints(&check(&[], &[])));
    }

    #[test]
    fn the_flag_alone_chooses_the_renderer() {
        assert!(clean(&check(&["--renderer", "gpu"], &[])));
    }

    #[test]
    fn the_variable_alone_chooses_the_renderer() {
        assert!(clean(&check(&[], &[("ATRIA_RENDERER", "gpu")])));
    }

    #[test]
    fn the_flag_wins_over_the_variable() {
        let software = check(&["--renderer", "software"], &[("ATRIA_RENDERER", "gpu")]);
        assert!(software.status.success() && lints(&software));
        assert!(clean(&check(
            &["--renderer", "gpu"],
            &[("ATRIA_RENDERER", "software")]
        )));
    }

    #[test]
    fn an_empty_variable_is_unset() {
        let output = check(&[], &[("ATRIA_RENDERER", "")]);
        assert!(!refused(&output), "{}", stderr(&output));
        assert!(lints(&output));
    }

    #[test]
    fn report_lints_for_the_renderer_it_is_given() {
        assert!(lints(&report(&[], &[])));
        assert!(clean(&report(&["--renderer", "gpu"], &[])));
        assert!(clean(&report(&[], &[("ATRIA_RENDERER", "gpu")])));
    }

    #[test]
    fn an_unknown_value_is_refused_where_it_is_used() {
        assert!(refused(&check(&["--renderer", "vulkan"], &[])));
        assert!(refused(&check(&[], &[("ATRIA_RENDERER", "vulkan")])));
        assert!(refused(&report(&[], &[("ATRIA_RENDERER", "vulkan")])));
        assert!(refused(&atria(&["--input-method", "yes"], &[])));
        assert!(refused(&atria(&["--renderer", "gpuu"], &[])));
    }

    #[test]
    fn the_shell_refuses_a_bad_variable_naming_it() {
        let output = atria(&[], &[("ATRIA_RENDERER", "GPU")]);
        assert!(refused(&output));
        assert!(
            stderr(&output).contains("ATRIA_RENDERER=GPU isn't one of software, gpu"),
            "{}",
            stderr(&output)
        );
        let output = atria(&[], &[("ATRIA_INPUT_METHOD", "on")]);
        assert!(refused(&output));
        assert!(
            stderr(&output).contains("ATRIA_INPUT_METHOD=on isn't one of off, touch, always"),
            "{}",
            stderr(&output)
        );
    }

    #[test]
    fn a_bad_variable_does_not_break_the_other_commands() {
        let bad = [("ATRIA_RENDERER", "bogus"), ("ATRIA_INPUT_METHOD", "on")];
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-env-docs");
        let out = out.to_str().unwrap();
        for args in [
            vec!["msg", "version"],
            vec!["completions", "bash"],
            vec!["docs", "--out", out],
        ] {
            let without = atria(&args, &[]);
            let with = atria(&args, &bad);
            assert_eq!(with.status.code(), without.status.code(), "{args:?}");
            assert_ne!(with.status.code(), Some(2), "{args:?}: {}", stderr(&with));
            assert_eq!(with.stdout, without.stdout, "{args:?}");
        }
    }

    #[test]
    fn the_variables_do_not_conflict_with_the_subcommands() {
        let env = [("ATRIA_RENDERER", "gpu"), ("ATRIA_INPUT_METHOD", "touch")];
        let msg = atria(&["msg", "reload"], &env);
        let text = stderr(&msg);
        assert!(
            !text.contains("cannot be used") && !text.contains("unexpected"),
            "{text}"
        );
        assert_ne!(msg.status.code(), Some(2), "{text}");
        let completions = atria(&["completions", "bash"], &env);
        assert!(completions.status.success(), "{}", stderr(&completions));
        assert_ne!(check(&[], &env).status.code(), Some(2));
    }

    #[test]
    fn help_names_the_variables_and_hides_their_values() {
        let env = [("ATRIA_RENDERER", "gpu"), ("ATRIA_INPUT_METHOD", "always")];
        let help = |args: &[&str], env: &[(&str, &str)]| {
            String::from_utf8_lossy(&atria(args, env).stdout).into_owned()
        };
        for args in [&["--help"][..], &["check", "--help"], &["report", "--help"]] {
            assert_eq!(help(args, &[]), help(args, &env), "{args:?}");
        }
        let top = help(&["--help"], &[]);
        for name in ["ATRIA_RENDERER", "ATRIA_INPUT_METHOD", "RUST_LOG"] {
            assert!(top.contains(name), "{top}");
        }
    }

    /// Only `main` reads the two variables; the code below it gets the choice passed in.
    #[test]
    fn nothing_below_main_reads_the_variables() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut found = Vec::new();
        let mut dirs = vec![crates];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != "tests" && entry.file_name() != "target" {
                        dirs.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    for read in ["var", "var_os"] {
                        for name in ["ATRIA_RENDERER", "ATRIA_INPUT_METHOD"] {
                            if text.contains(&format!("env::{read}(\"{name}\"")) {
                                found.push(path.clone());
                            }
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "{found:?}");
    }
}
