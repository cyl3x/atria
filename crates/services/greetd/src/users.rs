//! The users to log in as, from the user database (`/etc/passwd`), as display managers choose
//! them: accounts in the range of uids for people, with a shell that logs in.

use std::collections::HashSet;
use std::fs;
use std::ops::RangeInclusive;
use std::path::Path;

use tracing::warn;

use crate::state::{User, UserName};

/// `login.defs`' default range of uids for people.
const UIDS: RangeInclusive<u32> = 1000..=60000;

/// Shells that refuse a login: system accounts and Nix's build users have one.
const NO_LOGIN: [&str; 2] = ["nologin", "false"];

/// The users in `passwd` whose uid is in the range for people, by uid, with their avatars from
/// `avatars`. A file that can't be read has none, which is logged.
pub(crate) fn read(passwd: &Path, avatars: &Path) -> Vec<User> {
    match fs::read_to_string(passwd) {
        Ok(text) => parse(&text, &UIDS)
            .into_iter()
            .map(|(name, label)| User {
                avatar: avatar(avatars, &name),
                name: UserName(name),
                label,
            })
            .collect(),
        Err(error) => {
            warn!(file = %passwd.display(), %error, "can't read the users");
            Vec::new()
        }
    }
}

/// Login names and labels of the accounts in `text` to show, by uid. Malformed lines are skipped.
fn parse(text: &str, uids: &RangeInclusive<u32>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut users = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let &[name, _password, uid, _gid, gecos, _home, shell] = fields.as_slice() else {
            continue;
        };
        // `+` and `-` lines pull in NIS entries
        if name.is_empty() || name.starts_with(['+', '-']) {
            continue;
        }
        let Ok(uid) = uid.parse::<u32>() else {
            continue;
        };
        // an empty shell is /bin/sh
        let refuses = !shell.is_empty()
            && Path::new(shell)
                .file_name()
                .and_then(|shell| shell.to_str())
                .is_none_or(|shell| NO_LOGIN.contains(&shell));
        if !uids.contains(&uid) || refuses || !seen.insert(name) {
            continue;
        }
        let full_name = gecos.split(',').next().unwrap_or_default().trim();
        let label = if full_name.is_empty() {
            name
        } else {
            full_name
        };
        users.push((uid, name.to_owned(), label.to_owned()));
    }
    users.sort_by(|(a_uid, a_name, _), (b_uid, b_name, _)| {
        a_uid.cmp(b_uid).then_with(|| a_name.cmp(b_name))
    });
    users
        .into_iter()
        .map(|(_, name, label)| (name, label))
        .collect()
}

/// `AccountsService`'s picture of the user, a file named like them.
fn avatar(avatars: &Path, name: &str) -> Option<std::path::PathBuf> {
    // a name that would leave the directory has no picture
    if Path::new(name).file_name().and_then(|file| file.to_str()) != Some(name) {
        return None;
    }
    let path = avatars.join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const PASSWD: &str = "\
root:x:0:0:System administrator:/root:/run/current-system/sw/bin/bash
messagebus:x:4:4:D-Bus system message bus daemon user:/run/dbus:/run/current-system/sw/bin/nologin
bob:x:1001:100:Bob,,,:/home/bob:/bin/zsh
alice:x:1000:100:Alice Liddell,Room 1,,:/home/alice:/run/current-system/sw/bin/fish
nixbld1:x:30001:30000:Nix build user 1:/var/empty:/run/current-system/sw/bin/nologin
locked:x:1002:100::/home/locked:/bin/false
noshell:x:1003:100:::
malformed:x:1004
carol:x:not-a-number:100:Carol:/home/carol:/bin/sh
dave:x:1005:100::/home/dave:/bin/bash
alice:x:1006:100:Alice again:/home/alice2:/bin/bash
+nisuser:x:1007:100::/home/nis:/bin/bash
ghost:x:70000:100:Above the range:/home/ghost:/bin/bash
";

    #[test]
    fn people_with_a_login_shell_are_listed_by_uid() {
        assert_eq!(
            parse(PASSWD, &(1000..=60000)),
            [
                ("alice".to_owned(), "Alice Liddell".to_owned()),
                ("bob".to_owned(), "Bob".to_owned()),
                ("noshell".to_owned(), "noshell".to_owned()),
                ("dave".to_owned(), "dave".to_owned()),
            ]
        );
    }

    #[test]
    fn the_uid_range_decides_who_counts() {
        let names: Vec<String> = parse(PASSWD, &(0..=1000))
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["root", "alice"]);
    }

    #[test]
    fn avatars_come_from_the_icons_directory() {
        let dir = TempDir::new().unwrap();
        let passwd = dir.path().join("passwd");
        let icons = dir.path().join("icons");
        fs::write(&passwd, PASSWD).unwrap();
        fs::create_dir(&icons).unwrap();
        fs::write(icons.join("alice"), "png").unwrap();
        fs::create_dir(icons.join("bob")).unwrap();

        let users = read(&passwd, &icons);
        let avatars: Vec<_> = users.iter().map(|user| user.avatar.clone()).collect();
        assert_eq!(avatars, [Some(icons.join("alice")), None, None, None]);
        assert_eq!(avatar(&icons, "../alice"), None);
    }

    #[test]
    fn an_unreadable_database_has_no_users() {
        let dir = TempDir::new().unwrap();
        assert_eq!(read(&dir.path().join("passwd"), dir.path()), []);
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn passwd_text_of_any_kind_never_panics(text in "\\PC{0,300}") {
            drop(parse(&text, &(1000..=60000)));
        }

        #[test]
        fn passwd_lines_of_any_fields_never_panic(lines in vec(vec("[^:\\n]{0,12}", 5..9), 0..8)) {
            let text: String = lines.iter().map(|fields| fields.join(":") + "\n").collect();
            let users = parse(&text, &(1000..=60000));
            prop_assert!(users.len() <= lines.len());
        }

        #[test]
        fn an_account_is_listed_once_with_a_name(
            name in "[a-z]{1,8}",
            uid in 1000_u32..60000,
            copies in 1_usize..4,
        ) {
            let line = format!("{name}:x:{uid}:{uid}:::/bin/bash\n");
            let users = parse(&line.repeat(copies), &(1000..=60000));
            prop_assert_eq!(users, vec![(name.clone(), name)]);
        }
    }
}
