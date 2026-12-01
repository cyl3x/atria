//! What the `AudioProfiles` global declares: the view types its `.slint` file is generated from,
//! the projection from the published [`AudioState`] onto them, and its action.

use atria_core::definition::{Action, Project, View};

use crate::AudioState;
use crate::state::Card;

/// The profiles of the sound cards, such as a Bluetooth headset's A2DP and headset (HFP) profiles,
/// from the audio service on PipeWire.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "AudioProfiles", availability = "PipeWire")]
pub struct AudioProfilesView {
    /// The sound cards that list profiles: Bluetooth cards first, then by description and id; the
    /// ids stay put.
    #[view(key = name, watched)]
    pub cards: Vec<Card>,
}

impl Project<AudioState> for AudioProfilesView {
    fn project(state: &AudioState, (): &()) -> Self {
        Self {
            cards: state.cards.clone(),
        }
    }
}

/// Makes the profile `profile-id` the profile of the card `card-id`, and PipeWire's session manager
/// remembers it, as `pavucontrol` does; `cards` follows once PipeWire has made the change. A card
/// or profile `cards` doesn't list is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = card_id)]
pub struct SetProfile {
    /// The card's `AudioProfileCard.id`.
    pub card_id: String,
    /// The profile's `AudioProfile.id`.
    pub profile_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::CardProfile;

    fn headset() -> Card {
        Card {
            name: "bluez_card.AA_BB_CC_DD_EE_FF".into(),
            description: "soundcore AeroFit 2".into(),
            bluetooth_address: Some("AA:BB:CC:DD:EE:FF".into()),
            profiles: vec![
                CardProfile {
                    name: "a2dp-sink".into(),
                    description: "High Fidelity Playback (A2DP Sink)".into(),
                    available: true,
                    active: true,
                },
                CardProfile {
                    name: "headset-head-unit".into(),
                    description: "Headset Head Unit (HSP/HFP)".into(),
                    available: false,
                    active: false,
                },
            ],
        }
    }

    fn builtin() -> Card {
        Card {
            name: "alsa_card.pci-0000_00_1f.3".into(),
            description: "Built-in Audio".into(),
            bluetooth_address: None,
            profiles: Vec::new(),
        }
    }

    #[test]
    fn the_view_lists_cards_by_id_with_their_profiles() {
        let view = AudioProfilesView::project(
            &AudioState {
                cards: vec![headset(), builtin()],
                ..AudioState::default()
            },
            &(),
        );
        let ids: Vec<_> = view.cards.iter().map(|card| card.name.as_str()).collect();
        assert_eq!(
            ids,
            ["bluez_card.AA_BB_CC_DD_EE_FF", "alsa_card.pci-0000_00_1f.3"]
        );
        let bluetooth = &view.cards[0];
        assert_eq!(
            bluetooth.bluetooth_address.as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        let profiles: Vec<_> = bluetooth
            .profiles
            .iter()
            .map(|profile| (profile.name.as_str(), profile.available, profile.active))
            .collect();
        assert_eq!(
            profiles,
            [
                ("a2dp-sink", true, true),
                ("headset-head-unit", false, false)
            ]
        );
        assert_eq!(view.cards[1].bluetooth_address, None);
    }
}
