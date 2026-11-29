//! The users polkit offers for a request, from the accounts the system knows.
//!
//! polkit names users by uid and groups by gid; the helper takes login names. Names come from
//! the C library's name service (`getpwuid_r`, `getpwnam_r`, `getgrgid_r`), so a user that only
//! LDAP, SSSD or systemd-homed knows is offered like one in `/etc/passwd`. A lookup may block, so
//! [`expand`] and [`user_of`] run on the blocking pool; a lookup that fails leaves that identity
//! out.
//!
//! A user is one account. A group is the members it lists (`gr_mem`, resolved by name through the
//! name service) plus the users whose primary group it is. The second kind can only come from
//! the users `/etc/passwd` lists: a name service needn't enumerate its users, so a user known
//! only there whose primary group is this one isn't found unless the group lists them.

use std::collections::HashSet;

use atria_core::{MAX_NAME_CHARS, bounded_line, spawn_blocking};
use nix::unistd::{Gid, Group, Uid, User};
use tracing::debug;

use crate::state::{Identity, UserName};

/// An identity as polkit sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Raw {
    User(u32),
    Group(u32),
}

/// One account, from the name service or a line of the passwd file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    name: String,
    gecos: String,
}

/// The name service as far as identities need it. A lookup that finds nothing or fails is `None`.
pub(crate) trait Lookup {
    fn user_by_uid(&self, uid: u32) -> Option<Account>;
    fn user_by_name(&self, name: &str) -> Option<Account>;
    /// The login names a group lists.
    fn group_members(&self, gid: u32) -> Option<Vec<String>>;
}

/// The C library's name service.
struct System;

fn account(user: User) -> Account {
    Account {
        name: user.name,
        gecos: user.gecos.to_string_lossy().into_owned(),
    }
}

impl Lookup for System {
    fn user_by_uid(&self, uid: u32) -> Option<Account> {
        found(User::from_uid(Uid::from_raw(uid)), "user", uid).map(account)
    }

    fn user_by_name(&self, name: &str) -> Option<Account> {
        found(User::from_name(name), "user", name).map(account)
    }

    fn group_members(&self, gid: u32) -> Option<Vec<String>> {
        found(Group::from_gid(Gid::from_raw(gid)), "group", gid).map(|group| group.mem)
    }
}

fn found<T>(lookup: nix::Result<Option<T>>, kind: &str, key: impl std::fmt::Display) -> Option<T> {
    lookup
        .inspect_err(|error| debug!(kind, %key, %error, "name service lookup failed"))
        .ok()
        .flatten()
}

/// The users of the passwd file whose primary group is `gid`.
fn primary_members(passwd: &str, gid: u32) -> impl Iterator<Item = Account> + '_ {
    passwd.lines().filter_map(move |line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let line_gid: u32 = fields.nth(2)?.parse().ok()?;
        let gecos = fields.next()?;
        (line_gid == gid && !name.is_empty() && !name.starts_with(['+', '-'])).then(|| Account {
            name: name.to_owned(),
            gecos: gecos.to_owned(),
        })
    })
}

fn identity(account: &Account) -> Identity {
    let full_name = account.gecos.split(',').next().unwrap_or_default();
    Identity {
        name: UserName(account.name.clone()),
        // the user's account name or full name is text the dialog shows next to the password field
        label: bounded_line(
            if full_name.is_empty() {
                account.name.as_str()
            } else {
                full_name
            },
            MAX_NAME_CHARS,
        ),
    }
}

fn user_name(lookup: &impl Lookup, uid: u32) -> Option<UserName> {
    lookup
        .user_by_uid(uid)
        .map(|account| UserName(account.name))
}

/// The login name of `uid`, from the name service. Blocks on the blocking pool; `None` when the
/// uid is unknown or the lookup fails.
pub(crate) async fn user_of(uid: u32) -> Option<UserName> {
    spawn_blocking(move || user_name(&System, uid))
        .await
        .ok()
        .flatten()
}

/// The users `raw` stands for, in polkit's order and without repeats: a user is one account, a
/// group its members (named by the group, or having it as their primary group in `passwd`).
/// Unknown users and groups stand for nobody.
fn expand_with(raw: &[Raw], lookup: &impl Lookup, passwd: &str) -> Vec<Identity> {
    let mut seen = HashSet::new();
    let mut identities = Vec::new();
    let mut add = |account: Account| {
        if seen.insert(account.name.clone()) {
            identities.push(identity(&account));
        }
    };
    for raw in raw {
        match *raw {
            Raw::User(uid) => lookup.user_by_uid(uid).into_iter().for_each(&mut add),
            Raw::Group(gid) => {
                for member in lookup.group_members(gid).unwrap_or_default() {
                    if !member.is_empty() {
                        lookup.user_by_name(&member).into_iter().for_each(&mut add);
                    }
                }
                primary_members(passwd, gid).for_each(&mut add);
            }
        }
    }
    identities
}

/// [`expand_with`] on the machine's name service and `/etc/passwd`, on the blocking pool; an
/// unreadable passwd file only means no primary-group users.
pub(crate) async fn expand(raw: Vec<Raw>) -> Vec<Identity> {
    spawn_blocking(move || {
        let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
        expand_with(&raw, &System, &passwd)
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name service of its own: root and alice in the passwd file, carol and dave only here.
    struct Fake;

    fn acc(name: &str, gecos: &str) -> Account {
        Account {
            name: name.into(),
            gecos: gecos.into(),
        }
    }

    impl Lookup for Fake {
        fn user_by_uid(&self, uid: u32) -> Option<Account> {
            match uid {
                0 => Some(acc("root", "root")),
                1000 => Some(acc("alice", "Alice A,,,")),
                1001 => Some(acc("bob", "")),
                2000 => Some(acc("carol", "Carol")),
                _ => None,
            }
        }

        fn user_by_name(&self, name: &str) -> Option<Account> {
            [0, 1000, 1001, 2000, 2001]
                .into_iter()
                .filter_map(|uid| self.user_by_uid(uid))
                .chain([acc("dave", "Dave")])
                .find(|account| account.name == name)
        }

        fn group_members(&self, gid: u32) -> Option<Vec<String>> {
            match gid {
                10 => Some(vec![
                    "carol".into(),
                    "ghost".into(),
                    String::new(),
                    "alice".into(),
                ]),
                100 => Some(vec![]),
                _ => None,
            }
        }
    }

    const PASSWD: &str = "\
root:x:0:0:root:/root:/bin/bash
+@nis::::::
alice:x:1000:100:Alice A,,,:/home/alice:/bin/fish
bob:x:1001:100::/home/bob:/bin/bash
erin:x:1002:10:Erin:/home/erin:/bin/bash
broken line
";

    fn names(identities: &[Identity]) -> Vec<&str> {
        identities.iter().map(|id| id.name.0.as_str()).collect()
    }

    #[test]
    fn a_user_known_only_to_the_name_service_is_offered_with_its_full_name() {
        let identities = expand_with(&[Raw::User(2000), Raw::User(1000), Raw::User(0)], &Fake, "");
        assert_eq!(names(&identities), ["carol", "alice", "root"]);
        assert_eq!(identities[0].label, "Carol");
        assert_eq!(identities[1].label, "Alice A");
        assert_eq!(identities[2].label, "root", "no GECOS name: the login name");
        assert_eq!(user_name(&Fake, 1001), Some(UserName("bob".into())));
        assert_eq!(user_name(&Fake, 4242), None);
    }

    #[test]
    fn a_label_has_no_control_or_bidi_characters() {
        let label = identity(&acc("eve", "Eve\u{202e}gpj\nnext,,,")).label;
        assert_eq!(label, "Evegpj next");
    }

    #[test]
    fn a_group_lists_its_members_by_name_service_then_the_primary_group_users_of_passwd() {
        // carol and alice are listed (carol is NSS-only); ghost and the empty name have no account;
        // erin's primary group is 10 and only passwd says so
        let identities = expand_with(&[Raw::Group(10)], &Fake, PASSWD);
        assert_eq!(names(&identities), ["carol", "alice", "erin"]);
        let users = expand_with(&[Raw::Group(100)], &Fake, PASSWD);
        assert_eq!(names(&users), ["alice", "bob"]);
    }

    #[test]
    fn a_primary_group_user_the_name_service_alone_knows_is_not_found() {
        assert_eq!(expand_with(&[Raw::Group(100)], &Fake, ""), []);
    }

    #[test]
    fn nobody_is_listed_twice_and_the_unknown_are_nobody() {
        let identities = expand_with(
            &[
                Raw::User(1000),
                Raw::Group(10),
                Raw::User(7),
                Raw::Group(77),
            ],
            &Fake,
            PASSWD,
        );
        assert_eq!(names(&identities), ["alice", "carol", "erin"]);
        assert_eq!(expand_with(&[], &Fake, PASSWD), []);
    }

    #[test]
    fn passwd_lines_of_the_name_service_markers_are_skipped() {
        let passwd = "+@nis::::::\n-bad:x:5:10::/:/bin/sh\nok:x:6:10:Ok:/:/bin/sh\n";
        let accounts: Vec<Account> = primary_members(passwd, 10).collect();
        assert_eq!(accounts, [acc("ok", "Ok")]);
    }

    #[test]
    fn the_name_service_finds_root_and_nobody_made_up() {
        let system = System;
        assert_eq!(
            system.user_by_uid(0).map(|account| account.name),
            Some("root".to_owned())
        );
        assert_eq!(
            system.user_by_name("root").map(|account| account.name),
            Some("root".to_owned())
        );
        assert!(system.user_by_name("no-such-user-for-atria").is_none());
        let members = system.group_members(0).expect("root's group exists");
        assert!(
            members
                .iter()
                .all(|member| !member.is_empty() && member != "xyzzy")
        );
    }
}
