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
        let mut command = Command::new(env!("CARGO_BIN_EXE_atria"));
        command
            .args(args)
            .env_remove("ATRIA_RENDERER")
            .env_remove("ATRIA_INPUT_METHOD")
            .env_remove("WAYLAND_DISPLAY")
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

    fn lints(output: &Output) -> bool {
        stderr(output).contains(LINT)
    }

    fn refused(output: &Output) -> bool {
        output.status.code() == Some(2) && stderr(output).contains("invalid value")
    }

    #[test]
    fn neither_flag_nor_variable_is_software() {
        assert!(lints(&check(&[], &[])));
    }

    #[test]
    fn the_flag_alone_chooses_the_renderer() {
        assert!(!lints(&check(&["--renderer", "gpu"], &[])));
    }

    #[test]
    fn the_variable_alone_chooses_the_renderer() {
        assert!(!lints(&check(&[], &[("ATRIA_RENDERER", "gpu")])));
    }

    #[test]
    fn the_flag_wins_over_the_variable() {
        assert!(lints(&check(
            &["--renderer", "software"],
            &[("ATRIA_RENDERER", "gpu")]
        )));
        assert!(!lints(&check(
            &["--renderer", "gpu"],
            &[("ATRIA_RENDERER", "software")]
        )));
    }

    #[test]
    fn an_empty_variable_is_unset() {
        let output = check(&[], &[("ATRIA_RENDERER", ""), ("ATRIA_INPUT_METHOD", "")]);
        assert!(!refused(&output), "{}", stderr(&output));
        assert!(lints(&output));
    }

    #[test]
    fn an_unknown_value_is_refused_from_either_source() {
        assert!(refused(&check(&["--renderer", "vulkan"], &[])));
        assert!(refused(&check(&[], &[("ATRIA_RENDERER", "vulkan")])));
        assert!(refused(&check(&["--input-method", "sometimes"], &[])));
        assert!(refused(&check(&[], &[("ATRIA_INPUT_METHOD", "sometimes")])));
        assert!(refused(&atria(&[], &[("ATRIA_RENDERER", "GPU")])));
        assert!(refused(&atria(&["--input-method", "yes"], &[])));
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
    fn help_names_the_variables() {
        let help = String::from_utf8_lossy(&atria(&["--help"], &[]).stdout).into_owned();
        for name in ["ATRIA_RENDERER", "ATRIA_INPUT_METHOD", "RUST_LOG"] {
            assert!(help.contains(name), "{help}");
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
                    if text.contains("env::var(\"ATRIA_RENDERER\"")
                        || text.contains("env::var(\"ATRIA_INPUT_METHOD\"")
                    {
                        found.push(path);
                    }
                }
            }
        }
        assert!(found.is_empty(), "{found:?}");
    }
}
