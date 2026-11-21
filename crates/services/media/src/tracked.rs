//! The players the service follows and the published state as a function of what the mirror holds
//! and what the service keeps of each player besides: no read, no bus, so a test fills a mirror
//! and checks the result.
//!
//! MPRIS announces most of a player's state, but not its position as it moves. The mirror's
//! values are the player's; the position is kept here: where it was when it was read, against the
//! monotonic clock ([`Timestamp`]), moved on to the moment a status or a rate changes so that the
//! change doesn't rewrite the past, and read again when nothing else says where it is.

use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use atria_core::Pixels;
use atria_dbus::Mirror;
use tracing::debug;
use zbus::ObjectPath;
use zbus::names::OwnedUniqueName;

use crate::props::{self, PATH, PLAYER, ROOT};
use crate::state::{MediaState, PlaybackStatus, Player, PlayerName, Position, Timestamp, Track};

/// What a player's state was when its properties were last looked at: what a change is compared
/// with.
#[derive(Debug, Clone, PartialEq)]
struct Basis {
    status: PlaybackStatus,
    rate: f64,
    track: Track,
}

impl Basis {
    fn of(player: &Player) -> Self {
        Self {
            status: player.status,
            rate: player.rate,
            track: player.track.clone(),
        }
    }
}

/// What [`Tracked::observe`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The track changed, and nothing in what the mirror holds says where in it the player is.
    pub(crate) position_unknown: bool,
}

/// A player the run follows: its name, its owner and what the service keeps of it besides the
/// mirror's properties.
#[derive(Debug)]
pub(crate) struct Tracked {
    pub(crate) name: PlayerName,
    pub(crate) app: String,
    pub(crate) owner: OwnedUniqueName,
    /// Whether its connection runs in a sandbox, or couldn't be checked: its file art is dropped.
    sandboxed: bool,
    /// Tells this player from an earlier one under the same name, whose reads may still finish,
    /// and orders players by when they appeared.
    pub(crate) serial: u64,
    /// When it last started or stopped playing, counted by the run's plays; 0 if never seen
    /// playing.
    played: u64,
    basis: Option<Basis>,
    /// The `Position` the mirror held when it was last looked at, to tell a new one.
    mirrored: Option<Duration>,
    position: Option<Position>,
    /// Counts the jumps and the positions the mirror takes, so a read that started before one
    /// doesn't undo it.
    pub(crate) epoch: u64,
    /// The decoded art of the file the track names, once asked for.
    art: Option<Art>,
}

/// The art of one file: asked for once, `pixels` when it decoded.
#[derive(Debug)]
struct Art {
    file: String,
    pixels: Option<Pixels>,
}

impl Tracked {
    /// A player named `name`, whose application is `app`, owned by `owner`, which is `sandboxed`
    /// or not.
    pub(crate) fn new(
        name: PlayerName,
        app: String,
        owner: OwnedUniqueName,
        sandboxed: bool,
        serial: u64,
    ) -> Self {
        Self {
            name,
            app,
            owner,
            sandboxed,
            serial,
            played: 0,
            basis: None,
            mirrored: None,
            position: None,
            epoch: 0,
            art: None,
        }
    }

    /// A player named `name` on the connection of `self`, which the mirror already holds the
    /// objects of: it starts from what `self` has seen, since the mirror reports no change for an
    /// object it follows already, and its `Position` may be older than the player's own.
    pub(crate) fn sibling(&self, name: PlayerName, app: String, serial: u64) -> Self {
        Self {
            name,
            app,
            owner: self.owner.clone(),
            sandboxed: self.sandboxed,
            serial,
            played: self.played,
            basis: self.basis.clone(),
            mirrored: self.mirrored,
            position: self.position,
            epoch: self.epoch,
            art: None,
        }
    }

    /// The player as published, once the mirror has read its player interface.
    pub(crate) fn player(&self, mirror: &Mirror) -> Option<Player> {
        let owner = self.owner.inner();
        let path = ObjectPath::from_static_str_unchecked(PATH);
        let properties = mirror.get(owner, &path, PLAYER)?;
        let mut player = props::unread(self.name.clone(), &self.app);
        if let Some(root) = mirror.get(owner, &path, ROOT) {
            props::apply_root(root, &mut player);
        }
        props::apply_player(properties, &mut player);
        let art_url = std::mem::take(&mut player.track.art_url);
        player.track.art_file = props::art_file_of(&art_url, self.sandboxed);
        player.track.art_url = props::art_for(art_url, self.sandboxed);
        player.position = self.position;
        player.art = self
            .art
            .as_ref()
            .filter(|art| art.file == player.track.art_file)
            .and_then(|art| art.pixels.clone());
        Some(player)
    }

    /// The file whose art is to be decoded, when the track names one that wasn't asked for yet.
    fn art_wanted(&mut self, file: &str) -> Option<String> {
        if file.is_empty() || self.art.as_ref().is_some_and(|art| art.file == file) {
            return None;
        }
        self.art = Some(Art {
            file: file.to_owned(),
            pixels: None,
        });
        Some(file.to_owned())
    }

    /// The decoded art of `file`, dropped when the track has moved on to another file since.
    pub(crate) fn art_decoded(&mut self, file: &str, pixels: Option<Pixels>) {
        if let Some(art) = self.art.as_mut().filter(|art| art.file == file) {
            art.pixels = pixels;
        }
    }

    /// Takes in what the mirror holds of the player interface after a change, at `now`:
    ///
    /// - a start or stop of playback is counted in `plays`, which orders the players;
    /// - a change of status or rate moves the position on to `now` at the old rate, which stays
    ///   where it is from then on or runs at the new rate;
    /// - a `Position` that is new in the mirror (the first read, a signal that carries it, a read
    ///   after an invalidation) is where the player is at `now`.
    ///
    /// Nothing happens before the mirror has read the interface.
    pub(crate) fn observe(&mut self, mirror: &Mirror, now: Timestamp, plays: &mut u64) -> Observed {
        let Some(player) = self.player(mirror) else {
            return Observed::default();
        };
        let basis = Basis::of(&player);
        let playing = player.status == PlaybackStatus::Playing;
        let before = self.basis.replace(basis.clone());
        let was_playing = before
            .as_ref()
            .is_some_and(|before| before.status == PlaybackStatus::Playing);
        if playing != was_playing {
            *plays = plays.saturating_add(1);
            self.played = *plays;
        }
        let mut observed = Observed::default();
        if let Some(before) = &before {
            if before.status != basis.status || before.rate.to_bits() != basis.rate.to_bits() {
                self.position = self.position.map(|position| Position {
                    elapsed: position.at(now, was_playing, before.rate, before.track.length),
                    read_at: now,
                });
            }
            observed.position_unknown = before.track != basis.track;
        }
        let owner = self.owner.inner();
        let mirrored = mirror
            .get(owner, &ObjectPath::from_static_str_unchecked(PATH), PLAYER)
            .and_then(props::position);
        if mirrored != self.mirrored {
            self.mirrored = mirrored;
            if let Some(elapsed) = mirrored {
                // a read that began before this position is older than it
                self.epoch = self.epoch.wrapping_add(1);
                self.position = Some(Position {
                    elapsed,
                    read_at: now,
                });
                observed.position_unknown = false;
            }
        }
        observed
    }

    /// The player jumped to `elapsed` (`Seeked`), at `now`.
    pub(crate) fn seeked(&mut self, elapsed: Duration, now: Timestamp) {
        self.epoch = self.epoch.wrapping_add(1);
        self.position = Some(Position {
            elapsed,
            read_at: now,
        });
    }

    /// The player answered where it is (`Properties.Get`), read at `read_at` by a read that began
    /// in `epoch`; a jump since makes it stale, and it is dropped.
    pub(crate) fn position_read(&mut self, epoch: u64, elapsed: Duration, read_at: Timestamp) {
        if epoch == self.epoch {
            self.position = Some(Position { elapsed, read_at });
        }
    }
}

/// Takes in the change of the player interface of the connection `owner`, for every player name
/// it owns, at `now`; the serials of those that have to be asked where they are. The names of one
/// connection are one player to the playback order: a start or stop counts once for them, so they
/// stay in the order they appeared.
pub(crate) fn observe_owner(
    players: &mut [Tracked],
    owner: &OwnedUniqueName,
    mirror: &Mirror,
    now: Timestamp,
    plays: &mut u64,
) -> Vec<u64> {
    let first = *plays;
    let mut asked = Vec::new();
    for tracked in players.iter_mut().filter(|tracked| tracked.owner == *owner) {
        let mut own = first;
        if tracked.observe(mirror, now, &mut own).position_unknown {
            asked.push(tracked.serial);
        }
        *plays = (*plays).max(own);
    }
    asked
}

/// The connection `sender` jumped to `elapsed` (`Seeked`), at `now`: every name it owns.
pub(crate) fn seeked(players: &mut [Tracked], sender: &str, elapsed: Duration, now: Timestamp) {
    for tracked in players
        .iter_mut()
        .filter(|tracked| tracked.owner.as_str() == sender)
    {
        tracked.seeked(elapsed, now);
    }
}

/// The state: the players whose player interface has been read, the active one first: those
/// playing, the one that started last first; then those that played before, the one that stopped
/// last first; then those never seen playing, in the order they appeared. The position is the
/// run's. With it, the art files that still have to be decoded, by the serial of their player.
pub(crate) fn state(mirror: &Mirror, players: &mut [Tracked]) -> (MediaState, Vec<(u64, String)>) {
    let mut art = Vec::new();
    let mut shown: Vec<(&Tracked, Player)> = players
        .iter_mut()
        .filter_map(|tracked| {
            let player = tracked.player(mirror)?;
            if let Some(file) = tracked.art_wanted(&player.track.art_file) {
                art.push((tracked.serial, file));
            }
            Some((&*tracked, player))
        })
        .collect();
    shown.sort_by_key(|(tracked, player)| {
        (
            player.status != PlaybackStatus::Playing,
            Reverse(tracked.played),
            tracked.serial,
        )
    });
    let state = MediaState {
        players: shown.into_iter().map(|(_, player)| player).collect(),
        position: Duration::ZERO,
    };
    (state, art)
}

/// The most player names one connection may own: VLC owns two, and an app that owns hundreds is
/// not a player.
const MAX_PLAYERS_PER_OWNER: usize = 4;
/// The most players followed in all; the rest are skipped.
const MAX_PLAYERS: usize = 32;

/// The order players appeared in, from their unique names, which the bus numbers as connections
/// come: `:1.42`.
fn appearance(owner: &str) -> u64 {
    owner
        .rsplit('.')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or(u64::MAX)
}

/// The player names of `owners` that aren't followed yet, in the order the players appeared and
/// within the limits above (a name over them is skipped), with their application. Linear in the
/// names.
pub(crate) fn appeared<'a>(
    players: &[Tracked],
    owners: impl Iterator<Item = (&'a str, &'a OwnedUniqueName)>,
) -> Vec<(&'a str, &'a str, &'a OwnedUniqueName)> {
    let known: HashSet<&str> = players
        .iter()
        .map(|tracked| tracked.name.0.as_str())
        .collect();
    let mut fresh: Vec<_> = owners
        .filter(|(name, _owner)| !known.contains(name))
        .filter_map(|(name, owner)| Some((name, props::app_of(name)?, owner)))
        .collect();
    fresh.sort_by(|(a_name, _, a), (b_name, _, b)| {
        match appearance(a.as_str()).cmp(&appearance(b.as_str())) {
            Ordering::Equal => a_name.cmp(b_name),
            other => other,
        }
    });
    let mut per_owner: HashMap<&str, usize> = HashMap::new();
    for tracked in players {
        *per_owner.entry(tracked.owner.as_str()).or_default() += 1;
    }
    let mut total = players.len();
    fresh.retain(|(name, _app, owner)| {
        let count = per_owner.entry(owner.as_str()).or_default();
        if total >= MAX_PLAYERS || *count >= MAX_PLAYERS_PER_OWNER {
            debug!(player = name, %owner, "skipped: over the player limits");
            return false;
        }
        *count += 1;
        total += 1;
        true
    });
    fresh
}

#[cfg(test)]
mod tests {
    use zbus::Variant;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn at(seconds: u64) -> Timestamp {
        Timestamp(Duration::from_secs(seconds))
    }

    fn tracked(serial: u64) -> Tracked {
        Tracked::new(
            PlayerName(format!("org.mpris.MediaPlayer2.p{serial}")),
            format!("p{serial}"),
            OwnedUniqueName::try_from(format!(":1.{serial}")).unwrap(),
            false,
            serial,
        )
    }

    /// A mirror that holds `entries` for the player interface of `tracked`: a detached mirror
    /// takes each object once, so a change is a new mirror.
    fn filled(tracked: &Tracked, entries: Vec<(&str, Variant<'static>)>) -> Mirror {
        let mut mirror = Mirror::detached();
        mirror.fill(
            tracked.owner.inner(),
            &ObjectPath::from_static_str_unchecked(PATH),
            PLAYER,
            entries,
        );
        mirror
    }

    fn playback(
        status: &'static str,
        rate: f64,
        position: Option<i64>,
    ) -> Vec<(&'static str, Variant<'static>)> {
        let mut entries = vec![
            ("PlaybackStatus", Variant::from(status)),
            ("Rate", Variant::from(rate)),
        ];
        if let Some(position) = position {
            entries.push(("Position", Variant::from(position)));
        }
        entries
    }

    fn shown(mirror: &Mirror, players: &mut [Tracked]) -> MediaState {
        state(mirror, players).0
    }

    fn position(tracked: &Tracked) -> Option<(Duration, Timestamp)> {
        tracked
            .position
            .map(|position| (position.elapsed, position.read_at))
    }

    #[test]
    fn a_player_is_listed_once_its_player_interface_is_read_and_the_root_adds_to_it() {
        let mut player = tracked(1);
        let mut mirror = Mirror::detached();
        assert_eq!(
            shown(&mirror, std::slice::from_mut(&mut player)).players,
            []
        );
        mirror.fill(
            player.owner.inner(),
            &ObjectPath::from_static_str_unchecked(PATH),
            ROOT,
            [("Identity", Variant::from("One"))],
        );
        assert_eq!(
            shown(&mirror, std::slice::from_mut(&mut player)).players,
            []
        );
        mirror.fill(
            player.owner.inner(),
            &ObjectPath::from_static_str_unchecked(PATH),
            PLAYER,
            playback("Paused", 1.0, None),
        );
        let listed = shown(&mirror, std::slice::from_mut(&mut player)).players;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].identity, "One");
        assert_eq!(listed[0].app, "p1");
        assert_eq!(listed[0].status, PlaybackStatus::Paused);
    }

    #[test]
    fn the_first_read_takes_the_position_the_mirror_holds_as_read_now() {
        let mut one = tracked(1);
        let mirror = filled(&one, playback("Playing", 1.0, Some(10_000_000)));
        let mut plays = 0;
        let observed = one.observe(&mirror, at(100), &mut plays);
        assert_eq!(observed, Observed::default());
        assert_eq!(position(&one), Some((10 * SECOND, at(100))));
        assert_eq!((plays, one.played), (1, 1));
        let listed = shown(&mirror, std::slice::from_mut(&mut one)).players;
        assert_eq!(listed[0].position_at(at(105)), Some(15 * SECOND));
    }

    #[test]
    fn a_player_without_a_position_has_none() {
        let mut one = tracked(1);
        let mirror = filled(&one, playback("Paused", 1.0, None));
        one.observe(&mirror, at(100), &mut 0);
        assert_eq!(position(&one), None);
    }

    #[test]
    fn pausing_freezes_the_position_where_playback_had_got_to() {
        let mut one = tracked(1);
        let mut mirror = filled(&one, playback("Playing", 1.0, Some(10_000_000)));
        let mut plays = 0;
        one.observe(&mirror, at(100), &mut plays);
        // the mirror's Position is still the first one: only the status changed
        mirror = filled(&one, playback("Paused", 1.0, Some(10_000_000)));
        one.observe(&mirror, at(130), &mut plays);
        assert_eq!(position(&one), Some((40 * SECOND, at(130))));
        let listed = shown(&mirror, std::slice::from_mut(&mut one)).players;
        assert_eq!(listed[0].position_at(at(500)), Some(40 * SECOND));
        assert_eq!(plays, 2, "a stop counts like a start");
    }

    #[test]
    fn a_change_of_rate_moves_the_position_on_at_the_old_rate() {
        let mut one = tracked(1);
        let mut mirror = filled(&one, playback("Playing", 1.0, Some(0)));
        let mut plays = 0;
        one.observe(&mirror, at(100), &mut plays);
        mirror = filled(&one, playback("Playing", 2.0, Some(0)));
        one.observe(&mirror, at(110), &mut plays);
        assert_eq!(position(&one), Some((10 * SECOND, at(110))));
        assert_eq!(plays, 1);
        let listed = shown(&mirror, std::slice::from_mut(&mut one)).players;
        assert_eq!(listed[0].position_at(at(115)), Some(20 * SECOND));
    }

    #[test]
    fn a_position_that_is_new_in_the_mirror_is_where_the_player_is() {
        let mut one = tracked(1);
        let mut mirror = filled(&one, playback("Paused", 1.0, Some(5_000_000)));
        one.observe(&mirror, at(100), &mut 0);
        mirror = filled(&one, playback("Paused", 1.0, Some(5_000_000)));
        one.observe(&mirror, at(120), &mut 0);
        assert_eq!(
            position(&one),
            Some((5 * SECOND, at(100))),
            "the same value says nothing"
        );
        mirror = filled(&one, playback("Paused", 1.0, Some(60_000_000)));
        one.observe(&mirror, at(130), &mut 0);
        assert_eq!(position(&one), Some((60 * SECOND, at(130))));
    }

    #[test]
    fn a_new_track_without_a_position_in_the_change_has_to_be_asked_for() {
        let mut one = tracked(1);
        let song = |title: &'static str| {
            let mut entries = playback("Playing", 1.0, Some(50_000_000));
            entries.push((
                "Metadata",
                Variant::from(HashMap::from([("xesam:title", Variant::from(title))])),
            ));
            entries
        };
        let mut mirror = filled(&one, song("First"));
        assert_eq!(one.observe(&mirror, at(100), &mut 0), Observed::default());
        mirror = filled(&one, song("Second"));
        assert_eq!(
            one.observe(&mirror, at(110), &mut 0),
            Observed {
                position_unknown: true
            }
        );
        // the old position is kept until the answer comes
        assert_eq!(position(&one), Some((50 * SECOND, at(100))));
        // the same track with other properties changed isn't one
        let mut again = song("Second");
        again.push(("Shuffle", Variant::from(true)));
        mirror = filled(&one, again);
        assert_eq!(one.observe(&mirror, at(120), &mut 0), Observed::default());
    }

    #[test]
    fn a_jump_wins_over_a_read_that_started_before_it() {
        let mut one = tracked(1);
        let epoch = one.epoch;
        one.seeked(95 * SECOND, at(100));
        assert_eq!(position(&one), Some((95 * SECOND, at(100))));
        one.position_read(epoch, 12 * SECOND, at(101));
        assert_eq!(position(&one), Some((95 * SECOND, at(100))));
        one.position_read(one.epoch, 96 * SECOND, at(101));
        assert_eq!(position(&one), Some((96 * SECOND, at(101))));
    }

    #[test]
    fn the_active_player_is_the_one_that_started_playing_last() {
        let mut players: Vec<Tracked> = (1..=4).map(tracked).collect();
        let mut plays = 0;
        let statuses = ["Paused", "Playing", "Playing", "Paused"];
        for (index, (player, status)) in players.iter_mut().zip(statuses).enumerate() {
            let mirror = filled(player, playback(status, 1.0, None));
            player.observe(&mirror, at(100 + u64::try_from(index).unwrap()), &mut plays);
        }
        // player 4 played and stopped after it was first seen paused
        for (status, seconds) in [("Playing", 110), ("Paused", 111)] {
            let mirror = filled(&players[3], playback(status, 1.0, None));
            players[3].observe(&mirror, at(seconds), &mut plays);
        }
        let mut mirror = Mirror::detached();
        for (player, status) in players
            .iter()
            .zip(["Paused", "Playing", "Playing", "Paused"])
        {
            mirror.fill(
                player.owner.inner(),
                &ObjectPath::from_static_str_unchecked(PATH),
                PLAYER,
                playback(status, 1.0, None),
            );
        }
        let shown = shown(&mirror, &mut players);
        let order: Vec<&str> = shown
            .players
            .iter()
            .map(|player| player.app.as_str())
            .collect();
        // playing, the later start first; then the one that played before; then never seen playing
        assert_eq!(order, ["p3", "p2", "p4", "p1"]);
    }

    #[test]
    fn a_position_the_mirror_takes_makes_a_read_that_began_before_it_stale() {
        let mut one = tracked(1);
        let mirror = filled(&one, playback("Playing", 1.0, Some(5_000_000)));
        one.observe(&mirror, at(100), &mut 0);
        // a read begins, and then a signal brings the position of the next track
        let began = one.epoch;
        let mirror = filled(&one, playback("Playing", 1.0, Some(0)));
        one.observe(&mirror, at(110), &mut 0);
        assert_eq!(position(&one), Some((Duration::ZERO, at(110))));
        one.position_read(began, 190 * SECOND, at(111));
        assert_eq!(
            position(&one),
            Some((Duration::ZERO, at(110))),
            "the older answer is dropped"
        );
        one.position_read(one.epoch, SECOND, at(112));
        assert_eq!(position(&one), Some((SECOND, at(112))));
    }

    #[test]
    fn the_names_of_one_connection_follow_its_changes_and_keep_their_order() {
        let first = tracked(1);
        let mut second = first.sibling(
            PlayerName("org.mpris.MediaPlayer2.p1.instance2".into()),
            "p1".into(),
            2,
        );
        let mut players = vec![first, {
            second.serial = 2;
            second
        }];
        let owner = players[0].owner.clone();
        let mirror = filled(&players[0], playback("Playing", 1.0, Some(10_000_000)));
        let mut plays = 4;
        let asked = observe_owner(&mut players, &owner, &mirror, at(100), &mut plays);
        assert_eq!(asked, Vec::<u64>::new());
        assert_eq!(plays, 5, "one start for the connection");
        for player in &players {
            assert_eq!(position(player), Some((10 * SECOND, at(100))));
            assert_eq!(player.played, 5);
        }
        seeked(&mut players, owner.as_str(), 95 * SECOND, at(110));
        for player in &players {
            assert_eq!(position(player), Some((95 * SECOND, at(110))));
        }
        let order: Vec<u64> = shown(&mirror, &mut players)
            .players
            .iter()
            .map(|player| u64::from(player.name.0.ends_with("instance2")))
            .collect();
        assert_eq!(order, [0, 1], "the first name first");
    }

    #[test]
    fn a_name_that_joins_a_connection_starts_from_what_its_sibling_saw() {
        let mut first = tracked(1);
        let mirror = filled(&first, playback("Playing", 1.0, Some(10_000_000)));
        first.observe(&mirror, at(100), &mut 0);
        first.seeked(95 * SECOND, at(110));
        let joined = first.sibling(
            PlayerName("org.mpris.MediaPlayer2.other".into()),
            "other".into(),
            2,
        );
        // the mirror's own Position is still the old one: the sibling's is where the player is
        assert_eq!(position(&joined), Some((95 * SECOND, at(110))));
        assert_eq!((joined.epoch, joined.played), (first.epoch, first.played));
    }

    fn unique(number: usize) -> OwnedUniqueName {
        OwnedUniqueName::try_from(format!(":1.{number}")).unwrap()
    }

    fn followed(name: &str, owner: &OwnedUniqueName, serial: u64) -> Tracked {
        Tracked::new(
            PlayerName(name.to_owned()),
            "app".to_owned(),
            owner.clone(),
            false,
            serial,
        )
    }

    #[test]
    fn a_connection_keeps_its_first_four_names_and_all_in_all_thirty_two() {
        let greedy = unique(1);
        let others: Vec<_> = (2..40).map(unique).collect();
        let names: Vec<String> = (0..40)
            .map(|index| format!("org.mpris.MediaPlayer2.greedy{index:02}"))
            .collect();
        let other_names: Vec<String> = (2..40)
            .map(|index| format!("org.mpris.MediaPlayer2.other{index}"))
            .collect();
        let all = names
            .iter()
            .map(|name| (name.as_str(), &greedy))
            .chain(other_names.iter().map(String::as_str).zip(&others));
        let kept = appeared(&[], all);
        assert_eq!(
            kept.iter()
                .filter(|(_, _, owner)| **owner == greedy)
                .count(),
            4
        );
        assert_eq!(
            kept.len(),
            32,
            "4 of the greedy connection, 28 of the 38 others"
        );
        // the names that were followed count against the limits
        let known = [followed(&names[0], &greedy, 0)];
        let more = appeared(&known, names.iter().map(|name| (name.as_str(), &greedy)));
        assert_eq!(more.len(), 3);
    }

    #[test]
    fn what_is_not_a_player_name_is_left_out_and_the_apps_come_with_the_names() {
        let (one, two) = (unique(7), unique(3));
        let names = [
            ("org.mpris.MediaPlayer2.firefox.instance_1_23", &one),
            ("org.mpris.MediaPlayer2.playerctld", &two),
            ("org.mpris.MediaPlayer2.mpv", &two),
            ("org.example.Other", &two),
        ];
        let kept = appeared(&[], names.into_iter());
        let seen: Vec<(&str, &str)> = kept.iter().map(|(name, app, _)| (*name, *app)).collect();
        assert_eq!(
            seen,
            [
                ("org.mpris.MediaPlayer2.mpv", "mpv"),
                ("org.mpris.MediaPlayer2.firefox.instance_1_23", "firefox"),
            ],
            "by the order the connections came"
        );
    }

    #[test]
    fn five_thousand_names_are_sorted_out_in_linear_time() {
        let owners: Vec<_> = (0..5000).map(unique).collect();
        let names: Vec<String> = (0..5000)
            .map(|index| format!("org.mpris.MediaPlayer2.p{index}"))
            .collect();
        // players followed before the limits held, which a quadratic lookup would compare with
        // every name
        let known: Vec<_> = names
            .iter()
            .zip(&owners)
            .take(2500)
            .map(|(name, owner)| followed(name, owner, 0))
            .collect();
        let started = std::time::Instant::now();
        let kept = appeared(&known, names.iter().map(String::as_str).zip(&owners));
        assert!(kept.is_empty(), "over the limit already");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn art_is_asked_for_once_per_file_and_kept_only_for_the_file_the_track_names() {
        let mut one = tracked(1);
        assert_eq!(one.art_wanted(""), None);
        assert_eq!(one.art_wanted("/a.png"), Some("/a.png".to_owned()));
        assert_eq!(one.art_wanted("/a.png"), None, "still decoding");
        let pixels = Pixels::new(1, 1, &[1; 4]).unwrap();
        one.art_decoded("/a.png", Some(pixels.clone()));
        assert_eq!(one.art_wanted("/a.png"), None, "decoded");
        assert_eq!(one.art_wanted("/b.png"), Some("/b.png".to_owned()));
        // the answer for the file the track left is dropped
        one.art_decoded("/a.png", Some(pixels));
        assert!(one.art.as_ref().is_some_and(|art| art.pixels.is_none()));
    }
}
