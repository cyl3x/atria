//! Who a capture's application is, beyond its name: the Flatpak application id of its process,
//! which `Icons.app-icon` finds the icon by. The PipeWire thread reports the process of each
//! capture ([`Use::pid`]); this reads `/proc` off the services thread, once per process while its
//! capture lasts, and sets [`Use::app_id`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use atria_dbus::flatpak_app_id;

use crate::AudioState;

/// The Flatpak ids found so far, by process id, for as long as a capture of the process is listed.
#[derive(Debug)]
pub(crate) struct Identity {
    proc: PathBuf,
    flatpak: BTreeMap<u32, Option<String>>,
}

impl Identity {
    pub(crate) fn new(proc: PathBuf) -> Self {
        Self {
            proc,
            flatpak: BTreeMap::new(),
        }
    }

    /// Sets the `app_id` of every use whose process is in a Flatpak sandbox; the others keep the
    /// name's. Reads only processes not seen before, and forgets those no capture lists.
    pub(crate) async fn resolve(&mut self, state: &mut AudioState) {
        self.flatpak
            .retain(|pid, _| state.uses.iter().any(|used| used.pid == Some(*pid)));
        let unknown: Vec<u32> = state
            .uses
            .iter()
            .filter_map(|used| used.pid)
            .filter(|pid| !self.flatpak.contains_key(pid))
            .collect();
        if !unknown.is_empty() {
            let proc = self.proc.clone();
            let read = atria_core::spawn_blocking(move || {
                unknown
                    .into_iter()
                    .map(|pid| (pid, flatpak_app_id(&proc, pid)))
                    .collect::<Vec<_>>()
            })
            .await;
            // a job that panicked leaves the names in place and is asked again with the next state
            self.flatpak.extend(read.unwrap_or_default());
        }
        for used in &mut state.uses {
            if let Some(Some(id)) = used.pid.and_then(|pid| self.flatpak.get(&pid)) {
                used.app_id.clone_from(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use super::*;
    use crate::{NodeId, Use, UseKind};

    fn used(id: u32, pid: Option<u32>) -> Use {
        Use {
            id: NodeId(id),
            kind: UseKind::Microphone,
            app: "Firefox".into(),
            app_id: "firefox".into(),
            pid,
            device: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn state(uses: Vec<Use>) -> AudioState {
        AudioState {
            uses,
            ..AudioState::default()
        }
    }

    fn app_ids(state: &AudioState) -> Vec<&str> {
        state.uses.iter().map(|used| used.app_id.as_str()).collect()
    }

    #[tokio::test]
    async fn a_sandboxed_process_gives_its_flatpak_id_and_the_others_keep_the_name() {
        let proc = tempfile::tempdir().unwrap();
        let root = |pid: &str| proc.path().join(pid).join("root");
        fs::create_dir_all(root("10")).unwrap();
        fs::write(
            root("10").join(".flatpak-info"),
            "[Application]\nname=org.mozilla.firefox\n",
        )
        .unwrap();
        fs::create_dir_all(root("11")).unwrap();
        let mut identity = Identity::new(proc.path().to_owned());

        let mut shown = state(vec![
            used(1, Some(10)),
            used(2, Some(11)),
            used(3, None),
            used(4, Some(12)),
        ]);
        identity.resolve(&mut shown).await;
        assert_eq!(
            app_ids(&shown),
            ["org.mozilla.firefox", "firefox", "firefox", "firefox"],
            "a client without a pid, a pid that is gone and one outside a sandbox keep the name"
        );
    }

    #[tokio::test]
    async fn a_process_is_read_once_while_its_capture_lasts_and_again_after() {
        let proc = tempfile::tempdir().unwrap();
        let info = proc.path().join("10").join("root").join(".flatpak-info");
        fs::create_dir_all(info.parent().unwrap()).unwrap();
        fs::write(&info, "[Application]\nname=org.example.One\n").unwrap();
        let mut identity = Identity::new(proc.path().to_owned());

        let mut shown = state(vec![used(1, Some(10))]);
        identity.resolve(&mut shown).await;
        assert_eq!(app_ids(&shown), ["org.example.One"]);

        // the file changes behind the cache: the same process keeps its answer
        fs::write(&info, "[Application]\nname=org.example.Two\n").unwrap();
        let mut shown = state(vec![used(1, Some(10))]);
        identity.resolve(&mut shown).await;
        assert_eq!(app_ids(&shown), ["org.example.One"]);

        // no capture of the process: forgotten, so a recycled pid is read afresh
        identity.resolve(&mut state(Vec::new())).await;
        let mut shown = state(vec![used(1, Some(10))]);
        identity.resolve(&mut shown).await;
        assert_eq!(app_ids(&shown), ["org.example.Two"]);
    }
}
