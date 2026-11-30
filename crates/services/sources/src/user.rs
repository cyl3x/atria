//! The `User` global and its service: who runs the shell, and where their folders are.
//!
//! The account is the one of the process's uid, read from `passwd` once when the service starts.
//! The picture is `AccountsService`'s file in its icons directory named like the user, else
//! `~/.face`. The folders are `user-dirs.dirs`, read and watched while a counting window reads
//! them. Nothing here can be absent, so the global has no `available`.

use std::path::{Path, PathBuf};
use std::task::{Context, Poll};

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::{Project, View, service};
use atria_core::{EntryChange, FileEvent, FileWatch, FileWatchError};
use tracing::warn;

use crate::source::{Watched, place, read_file};
use crate::user_dirs::{self, UserDirs};

/// Who runs the shell: the login and the name to show, the picture, and the well-known folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "User")]
pub(crate) struct UserView {
    /// The login name.
    pub id: String,
    /// The name to show: the account's full name, or its login name.
    pub name: String,
    /// The user's picture, a file's path for `Images.contain`; empty while `!has-avatar`.
    #[view(has_doc = "Whether the user has a picture.")]
    pub avatar: Option<String>,
    /// The user's well-known folders, from `user-dirs.dirs` in `$XDG_CONFIG_HOME` (`~/.config`):
    /// the folder the user chose, else the English name under the home directory. Empty until a
    /// counting window reads it for the first time, and while `$HOME` isn't set. It follows the
    /// file while a counting window reads it.
    #[view(watched)]
    pub dirs: UserDirs,
}

/// What the service publishes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserState {
    /// The login name.
    pub id: String,
    /// The name to show.
    pub name: String,
    /// The picture's path.
    pub avatar: Option<String>,
    /// The folders, as last read.
    pub dirs: UserDirs,
}

impl Project<UserState> for UserView {
    fn project(state: &UserState, (): &()) -> Self {
        Self {
            id: state.id.clone(),
            name: state.name.clone(),
            avatar: state.avatar.clone(),
            dirs: state.dirs.clone(),
        }
    }
}

/// Where the service finds the account and its files.
#[derive(Debug, Clone)]
pub struct UserConfig {
    /// The account database, `/etc/passwd`.
    pub passwd: PathBuf,
    /// `AccountsService`'s icons directory, where a file named like a user is their picture.
    pub avatars: PathBuf,
    /// The home directory; empty when it isn't known.
    pub home: String,
    /// `$XDG_CONFIG_HOME`, where `user-dirs.dirs` is unless it is unset or not absolute.
    pub config_home: Option<String>,
    /// The account the shell runs as.
    pub uid: u32,
}

impl UserConfig {
    /// The machine's own: `/etc/passwd`, `/var/lib/AccountsService/icons`, `$HOME`,
    /// `$XDG_CONFIG_HOME` and this process's user.
    #[must_use]
    pub fn system() -> Self {
        Self {
            passwd: PathBuf::from("/etc/passwd"),
            avatars: PathBuf::from("/var/lib/AccountsService/icons"),
            home: std::env::var("HOME").unwrap_or_default(),
            config_home: std::env::var("XDG_CONFIG_HOME").ok(),
            uid: rustix::process::getuid().as_raw(),
        }
    }
}

/// The user service.
#[derive(Debug)]
pub struct User {
    home: String,
    /// `user-dirs.dirs`, and its watch while a counting window reads the folders.
    dirs_file: PathBuf,
    dirs_watch: Option<Watched>,
}

#[service(state = UserState, view = UserView)]
impl User {
    async fn start(
        config: &UserConfig,
        ctx: &mut Ctx<Self>,
    ) -> Result<Self, std::convert::Infallible> {
        let read = config.clone();
        let (id, name, avatar) = atria_core::spawn_blocking(move || account(&read))
            .await
            .unwrap_or_default();
        ctx.publish(UserState {
            id,
            name,
            avatar,
            dirs: UserDirs::default(),
        });
        Ok(Self {
            dirs_file: user_dirs::file_in(&config.home, config.config_home.as_deref()),
            home: config.home.clone(),
            dirs_watch: None,
        })
    }

    /// The folders are followed while a window reads them.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if demand.reads(UserView::DIRS) {
            work.held("dirs", Self::dirs_begin, Self::dirs_end);
        }
        if self.dirs_watch.is_some() {
            work.source("dirs-watch", Self::poll_dirs_watch, Self::dirs_changed);
        }
        work
    }
}

impl User {
    /// A counting window reads the folders: the file is watched, then read, so a change in
    /// between isn't missed.
    fn dirs_begin(&mut self, ctx: &mut Ctx<Self>) {
        self.place_dirs_watch();
        self.read_dirs(ctx);
    }

    /// No window reads the folders any more: the watch goes, the last value stays.
    fn dirs_end(&mut self, _ctx: &mut Ctx<Self>) {
        self.dirs_watch = None;
    }

    fn place_dirs_watch(&mut self) {
        let (mut watch, earlier) = match self.dirs_watch.take() {
            Some(Watched { watch, id }) => (watch, Some(id)),
            None => match FileWatch::new() {
                Ok(watch) => (watch, None),
                Err(error) => {
                    warn!(%error, "can't watch the user directories' file");
                    return;
                }
            },
        };
        match place(&mut watch, &self.dirs_file, true, earlier) {
            Ok(id) => self.dirs_watch = Some(Watched { watch, id }),
            Err(error) => warn!(%error, "can't watch the user directories' file"),
        }
    }

    fn poll_dirs_watch(&mut self, cx: &mut Context<'_>) -> Poll<Result<FileEvent, FileWatchError>> {
        match &mut self.dirs_watch {
            Some(watched) => watched.watch.poll_event(cx),
            None => Poll::Pending,
        }
    }

    fn dirs_changed(&mut self, event: Result<FileEvent, FileWatchError>, ctx: &mut Ctx<Self>) {
        match event {
            Ok(FileEvent::Entry {
                change: EntryChange::Changed,
                ..
            }) => {}
            Ok(_) => self.place_dirs_watch(),
            Err(error) => {
                warn!(%error, "the user directories' file isn't watched any more");
                self.dirs_watch = None;
            }
        }
        self.read_dirs(ctx);
    }

    /// Reads the file on the blocking pool; a file that isn't there gives the defaults.
    fn read_dirs(&mut self, ctx: &mut Ctx<Self>) {
        let file = self.dirs_file.clone();
        ctx.spawn(
            async move {
                atria_core::spawn_blocking(move || read_file(&file).unwrap_or_default())
                    .await
                    .unwrap_or_default()
            },
            Self::dirs_read,
        );
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "a handler takes the result of its call"
    )]
    fn dirs_read(&mut self, text: String, ctx: &mut Ctx<Self>) {
        let dirs = user_dirs::parse(&text, &self.home);
        ctx.update(|state| state.dirs = dirs);
    }
}

/// The login, the name to show and the picture of the account `config.uid`; empty where `passwd`
/// has none.
fn account(config: &UserConfig) -> (String, String, Option<String>) {
    let text = read_file(&config.passwd).unwrap_or_default();
    let Some((id, name)) = find(&text, config.uid) else {
        return Default::default();
    };
    let avatar = avatar(&config.avatars, &id)
        .or_else(|| {
            let face = Path::new(&config.home).join(".face");
            (!config.home.is_empty() && face.is_file()).then_some(face)
        })
        .and_then(|path| path.to_str().map(str::to_owned));
    (id, name, avatar)
}

/// The login name and the name to show of the account with `uid` in `passwd`'s `text`: the first
/// field of the comment, else the login.
fn find(text: &str, uid: u32) -> Option<(String, String)> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        let login = fields.next().filter(|login| !login.is_empty())?;
        let line_uid: u32 = fields.nth(1)?.parse().ok()?;
        if line_uid != uid {
            return None;
        }
        let comment = fields.nth(1).unwrap_or_default();
        let name = comment
            .split(',')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(login);
        Some((login.to_owned(), name.to_owned()))
    })
}

/// `AccountsService`'s picture of the user, a file named like them.
fn avatar(avatars: &Path, name: &str) -> Option<PathBuf> {
    // a name that would leave the directory has no picture
    if Path::new(name).file_name().and_then(|file| file.to_str()) != Some(name) {
        return None;
    }
    let path = avatars.join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::{Service as _, check_generated};

    use super::*;

    const PASSWD: &str = "\
root:x:0:0:System administrator:/root:/bin/bash
alice:x:1000:100:Alice Liddell,Room 1,,:/home/alice:/bin/fish
bob:x:1001:100::/home/bob:/bin/zsh
broken:x
";

    fn config(dir: &Path) -> UserConfig {
        UserConfig {
            passwd: dir.join("passwd"),
            avatars: dir.join("icons"),
            home: dir.join("home").to_str().unwrap().to_owned(),
            config_home: None,
            uid: 1000,
        }
    }

    async fn started(config: &UserConfig) -> (User, Ctx<User>) {
        let mut ctx = Ctx::detached();
        let user = User::start(config, &mut ctx).await.unwrap();
        (user, ctx)
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&User::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_account_is_the_uid_s_and_its_name_the_first_comment_field_or_the_login() {
        assert_eq!(
            find(PASSWD, 1000),
            Some(("alice".into(), "Alice Liddell".into()))
        );
        assert_eq!(find(PASSWD, 1001), Some(("bob".into(), "bob".into())));
        assert_eq!(find("broken:x", 0), None, "a line without a uid is none");
        assert_eq!(find(PASSWD, 4242), None);
        assert_eq!(find("", 0), None);
    }

    #[tokio::test]
    async fn the_picture_is_accountsservices_else_face_else_none() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("passwd"), PASSWD).unwrap();
        fs::create_dir_all(dir.path().join("home")).unwrap();
        let config = config(dir.path());

        let (_user, ctx) = started(&config).await;
        assert_eq!(ctx.published().id, "alice");
        assert_eq!(ctx.published().name, "Alice Liddell");
        assert_eq!(ctx.published().avatar, None);

        let face = dir.path().join("home/.face");
        fs::write(&face, "png").unwrap();
        let (_user, ctx) = started(&config).await;
        assert_eq!(ctx.published().avatar.as_deref(), face.to_str());

        fs::create_dir_all(dir.path().join("icons")).unwrap();
        let icon = dir.path().join("icons/alice");
        fs::write(&icon, "png").unwrap();
        let (_user, ctx) = started(&config).await;
        assert_eq!(ctx.published().avatar.as_deref(), icon.to_str());
    }

    #[tokio::test]
    async fn a_missing_passwd_leaves_the_user_empty() {
        let dir = tempfile::tempdir().unwrap();
        let (_user, ctx) = started(&config(dir.path())).await;
        assert_eq!(ctx.published(), &UserState::default());
    }

    #[tokio::test]
    async fn the_user_dirs_are_read_and_followed_while_a_window_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("user-dirs.dirs");
        fs::write(&file, "XDG_PICTURES_DIR=\"$HOME/Bilder\"\n").unwrap();
        let mut config = config(dir.path());
        config.home = "/home/ann".to_owned();
        let (mut user, mut ctx) = started(&config).await;
        user.dirs_file = file.clone();
        let reading = Demand::default().read(UserView::DIRS);
        assert_eq!(
            user.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );
        assert_eq!(user.work_for(&reading).described(), ["dirs[()](held, ())"]);

        user.dirs_begin(&mut ctx);
        Ctx::settle(&mut user, &mut ctx).await.unwrap();
        let dirs = ctx.published().dirs.clone();
        assert_eq!(dirs.pictures, "/home/ann/Bilder");
        assert_eq!(dirs.music, "/home/ann/Music");
        assert_eq!(
            user.work_for(&reading).described(),
            ["dirs[()](held, ())", "dirs-watch"]
        );

        fs::write(&file, "XDG_PICTURES_DIR=\"$HOME/Fotos\"\n").unwrap();
        let event = std::future::poll_fn(|cx| user.poll_dirs_watch(cx)).await;
        user.dirs_changed(event, &mut ctx);
        Ctx::settle(&mut user, &mut ctx).await.unwrap();
        assert_eq!(ctx.published().dirs.pictures, "/home/ann/Fotos");

        user.dirs_end(&mut ctx);
        assert_eq!(
            user.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );
    }
}
