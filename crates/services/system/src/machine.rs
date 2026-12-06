//! What names the machine: its operating system and its processor.

/// The `PRETTY_NAME` of an `os-release` file, else its `NAME`; empty without either.
pub(crate) fn os_name(text: &str) -> String {
    let value = |key: &str| {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            .map(unquote)
            .find(|value| !value.is_empty())
    };
    value("PRETTY_NAME")
        .or_else(|| value("NAME"))
        .unwrap_or_default()
}

/// A shell-quoted `os-release` value: one pair of quotes dropped, a backslash taking the
/// character after it.
fn unquote(value: &str) -> String {
    let value = value.trim();
    let inner = ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

/// The `model name` of the first processor in `/proc/cpuinfo`; empty where the kernel gives none
/// (several architectures name no model there).
pub(crate) fn cpu_model(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "model name").then(|| value.trim().to_owned())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pretty_name_wins_over_the_name() {
        let text = "NAME=\"Fedora Linux\"\nVERSION=\"40\"\nPRETTY_NAME=\"Fedora Linux 40 (Workstation)\"\nID=fedora\n";
        assert_eq!(os_name(text), "Fedora Linux 40 (Workstation)");
    }

    #[test]
    fn the_name_stands_in_and_quotes_are_optional() {
        assert_eq!(os_name("ID=arch\nNAME=Arch\n"), "Arch");
        assert_eq!(os_name("NAME='Single Quoted'\n"), "Single Quoted");
        assert_eq!(os_name("PRETTY_NAME=\"\"\nNAME=Kept\n"), "Kept");
    }

    #[test]
    fn escapes_are_resolved_and_look_alike_keys_are_not_taken() {
        assert_eq!(
            os_name("PRETTY_NAME=\"say \\\"hi\\\" \\$x\"\n"),
            "say \"hi\" $x"
        );
        assert_eq!(os_name("MY_PRETTY_NAME=x\nPRETTY_NAME_X=y\n"), "");
    }

    #[test]
    fn missing_or_malformed_os_release_is_empty() {
        assert_eq!(os_name(""), "");
        assert_eq!(
            os_name("garbage\n=\nNAME\nPRETTY_NAME=\"unterminated\n"),
            "\"unterminated"
        );
        assert_eq!(os_name("NAME=trailing\\"), "trailing");
    }

    #[test]
    fn the_first_processors_model_is_taken() {
        let text = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: 13th Gen Intel(R) Core(TM) i7-1365U\ncpu MHz\t\t: 400.0\n\nprocessor\t: 1\nmodel name\t: Other\n";
        assert_eq!(cpu_model(text), "13th Gen Intel(R) Core(TM) i7-1365U");
    }

    #[test]
    fn no_model_or_no_file_is_empty() {
        assert_eq!(cpu_model("processor : 0\nBogoMIPS : 108.00\n"), "");
        assert_eq!(cpu_model(""), "");
        assert_eq!(cpu_model("model name"), "");
    }
}
