//! What a device is, from the properties PipeWire gives its node: `device.form-factor`,
//! `device.bus` and `device.icon-name`, and the direction its `media.class` says.

use crate::state::{DeviceBus, DeviceKind, Direction};

/// The kind of a node: its form factor says most, a name of its icon fills in where the form
/// factor is missing or doesn't say, and the direction decides between what a form factor can be
/// for an output and for an input.
///
/// - `HDMI` and `DisplayPort` are found by the icon (`…hdmi…`, `…displayport…`) or the form factor
///   `tv`: ports of a graphics card often carry no form factor of their own.
/// - `headphone` is headphones; `headset`, `hands-free` and `handset` are headsets.
/// - `speaker`, `hifi`, `car`, `portable`, `computer` and `internal` are what plays or records
///   sound in the machine or beside it: speakers as an output, a microphone as an input.
/// - `microphone` and `webcam` are microphones, as an input; an output with either is `other`.
/// - Without a form factor, the icon decides (`headphone`, `headset`, `speaker`, `microphone` in
///   its name); without that, `other`.
pub(crate) fn kind_of(
    direction: Direction,
    form_factor: Option<&str>,
    icon_name: Option<&str>,
) -> DeviceKind {
    let icon = icon_name.unwrap_or_default().to_ascii_lowercase();
    let form = form_factor.unwrap_or_default().to_ascii_lowercase();
    if form == "tv" || icon.contains("hdmi") || icon.contains("displayport") {
        return DeviceKind::Hdmi;
    }
    let from_form = match form.as_str() {
        "headphone" => Some(DeviceKind::Headphones),
        "headset" | "hands-free" | "handset" => Some(DeviceKind::Headset),
        "speaker" | "hifi" | "car" | "portable" | "computer" | "internal" => {
            Some(DeviceKind::Speaker)
        }
        "microphone" | "webcam" => Some(DeviceKind::Microphone),
        _ => None,
    };
    let kind = from_form.unwrap_or_else(|| {
        if icon.contains("headphone") {
            DeviceKind::Headphones
        } else if icon.contains("headset") {
            DeviceKind::Headset
        } else if icon.contains("speaker") {
            DeviceKind::Speaker
        } else if icon.contains("microphone") {
            DeviceKind::Microphone
        } else {
            DeviceKind::Other
        }
    });
    match (kind, direction) {
        (DeviceKind::Speaker, Direction::Input) => DeviceKind::Microphone,
        (DeviceKind::Microphone, Direction::Output) => DeviceKind::Other,
        (kind, _) => kind,
    }
}

/// The bus of a node, from `device.bus`. `isa`, `platform` and `i2c` are the machine's own.
pub(crate) fn bus_of(bus: Option<&str>) -> DeviceBus {
    match bus.map(str::to_ascii_lowercase).as_deref() {
        Some("usb") => DeviceBus::Usb,
        Some("bluetooth") => DeviceBus::Bluetooth,
        Some("pci") => DeviceBus::Pci,
        Some("isa" | "platform" | "i2c") => DeviceBus::Internal,
        _ => DeviceBus::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: Direction = Direction::Output;
    const IN: Direction = Direction::Input;

    #[test]
    fn every_form_factor_maps_onto_a_kind() {
        let of = |direction, form| kind_of(direction, Some(form), None);
        for (form, output, input) in [
            ("internal", DeviceKind::Speaker, DeviceKind::Microphone),
            ("speaker", DeviceKind::Speaker, DeviceKind::Microphone),
            ("handset", DeviceKind::Headset, DeviceKind::Headset),
            ("tv", DeviceKind::Hdmi, DeviceKind::Hdmi),
            ("webcam", DeviceKind::Other, DeviceKind::Microphone),
            ("microphone", DeviceKind::Other, DeviceKind::Microphone),
            ("headset", DeviceKind::Headset, DeviceKind::Headset),
            ("headphone", DeviceKind::Headphones, DeviceKind::Headphones),
            ("hands-free", DeviceKind::Headset, DeviceKind::Headset),
            ("car", DeviceKind::Speaker, DeviceKind::Microphone),
            ("hifi", DeviceKind::Speaker, DeviceKind::Microphone),
            ("computer", DeviceKind::Speaker, DeviceKind::Microphone),
            ("portable", DeviceKind::Speaker, DeviceKind::Microphone),
        ] {
            assert_eq!(of(OUT, form), output, "{form} as an output");
            assert_eq!(of(IN, form), input, "{form} as an input");
        }
    }

    #[test]
    fn a_missing_or_unknown_form_factor_leaves_it_to_the_icon() {
        assert_eq!(kind_of(OUT, None, None), DeviceKind::Other);
        assert_eq!(kind_of(OUT, Some("toaster"), None), DeviceKind::Other);
        assert_eq!(
            kind_of(OUT, None, Some("audio-headphones")),
            DeviceKind::Headphones
        );
        assert_eq!(
            kind_of(OUT, Some("toaster"), Some("audio-headset-bluetooth")),
            DeviceKind::Headset
        );
        assert_eq!(
            kind_of(IN, None, Some("audio-input-microphone")),
            DeviceKind::Microphone
        );
        assert_eq!(
            kind_of(OUT, None, Some("audio-speakers")),
            DeviceKind::Speaker
        );
    }

    #[test]
    fn hdmi_is_found_by_its_icon_whatever_the_form_factor_says() {
        assert_eq!(
            kind_of(OUT, Some("internal"), Some("audio-card-hdmi")),
            DeviceKind::Hdmi
        );
        assert_eq!(
            kind_of(OUT, None, Some("video-display-DisplayPort")),
            DeviceKind::Hdmi
        );
    }

    #[test]
    fn a_bus_is_one_of_five() {
        assert_eq!(bus_of(Some("usb")), DeviceBus::Usb);
        assert_eq!(bus_of(Some("bluetooth")), DeviceBus::Bluetooth);
        assert_eq!(bus_of(Some("pci")), DeviceBus::Pci);
        assert_eq!(bus_of(Some("isa")), DeviceBus::Internal);
        assert_eq!(bus_of(Some("platform")), DeviceBus::Internal);
        assert_eq!(bus_of(Some("firewire")), DeviceBus::Other);
        assert_eq!(bus_of(None), DeviceBus::Other);
    }
}
