//! The SPA pods the service reads and writes: a node's `Props`, a device's `Route` and profiles,
//! and the writes that change their volume or mute or a device's profile. What the values mean is
//! the volume module's and the model's. A reader returns `None` for a pod that doesn't parse.

use std::io::Cursor;
use std::panic;

use pipewire::spa::pod::deserialize::PodDeserializer;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Property, Value, ValueArray};
use pipewire::spa::sys as spa;
use pipewire::spa::utils::Id;
use tracing::warn;

use crate::volume;

/// The volume part of a `Props` object, as PipeWire sends it: volumes linear, positions as SPA ids.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Props {
    pub(crate) volumes: Option<Vec<f32>>,
    pub(crate) positions: Option<Vec<u32>>,
    pub(crate) mute: Option<bool>,
    pub(crate) step: Option<f32>,
    /// What a sink's monitor ports record at, per channel as `volumes`.
    pub(crate) monitor_volumes: Option<Vec<f32>>,
    pub(crate) monitor_mute: Option<bool>,
}

/// One of a device's active routes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Route {
    /// The route's index among the device's routes, as a write names it.
    pub(crate) index: i32,
    /// The card profile device it routes, which a node names with `card.profile.device`.
    pub(crate) device: i32,
    pub(crate) props: Option<Props>,
    /// Its port says it's unplugged; not when it says nothing.
    pub(crate) unavailable: bool,
}

/// One of a device's routes as `EnumRoute` lists it, active or not.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RouteChoice {
    /// The route's index among the device's routes, as a write names it.
    pub(crate) index: Option<i32>,
    /// The route's name, such as `analog-output-headphones`.
    pub(crate) name: Option<String>,
    /// Such as `Headphones`; the name when the pod has none.
    pub(crate) description: Option<String>,
    /// The card profile devices it can serve.
    pub(crate) devices: Vec<i32>,
    /// Its port says it's unplugged; not when it says nothing.
    pub(crate) unavailable: bool,
}

/// One of a device's profiles as `EnumProfile` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProfileChoice {
    /// The profile's index among the device's profiles, as the `Profile` param and a write name it.
    pub(crate) index: i32,
    /// Such as `a2dp-sink`, `headset-head-unit` or `off`.
    pub(crate) name: String,
    /// Such as `High Fidelity Playback (A2DP Sink)`; the name when the pod has none.
    pub(crate) description: String,
    /// The profile says it's unavailable; not when it says nothing.
    pub(crate) unavailable: bool,
}

/// A change to a node's or route's volume or mute, cubic; the monitor's only on a node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Change {
    Volumes(Vec<f32>),
    Mute(bool),
    MonitorVolumes(Vec<f32>),
    MonitorMute(bool),
}

fn object(pod: &[u8]) -> Option<Object> {
    // libspa's deserializer panics on some malformed pods, and it runs inside PipeWire's C
    // callbacks, where a panic aborts the process
    match panic::catch_unwind(|| PodDeserializer::deserialize_any_from(pod)) {
        Ok(Ok((_, Value::Object(object)))) => Some(object),
        Ok(Ok(_) | Err(_)) => None,
        Err(_panicked) => {
            warn!(pod = ?pod, "a pod libspa can't parse, skipped");
            None
        }
    }
}

fn props_of(object: &Object) -> Option<Props> {
    if object.type_ != spa::SPA_TYPE_OBJECT_Props {
        return None;
    }
    let mut props = Props::default();
    for property in &object.properties {
        match (property.key, &property.value) {
            (spa::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(volumes))) => {
                props.volumes = Some(volumes.clone());
            }
            (spa::SPA_PROP_channelMap, Value::ValueArray(ValueArray::Id(positions))) => {
                props.positions = Some(positions.iter().map(|id| id.0).collect());
            }
            (spa::SPA_PROP_mute, Value::Bool(mute)) => props.mute = Some(*mute),
            (spa::SPA_PROP_volumeStep, Value::Float(step)) => props.step = Some(*step),
            (spa::SPA_PROP_monitorVolumes, Value::ValueArray(ValueArray::Float(volumes))) => {
                props.monitor_volumes = Some(volumes.clone());
            }
            (spa::SPA_PROP_monitorMute, Value::Bool(mute)) => props.monitor_mute = Some(*mute),
            _ => {}
        }
    }
    Some(props)
}

/// Reads a node's `Props` param. `None` when the pod isn't a `Props` object.
pub(crate) fn props(pod: &[u8]) -> Option<Props> {
    props_of(&object(pod)?)
}

/// Reads a device's `Route` param. `None` when the pod isn't a route object or lacks its index or
/// device.
pub(crate) fn route(pod: &[u8]) -> Option<Route> {
    let object = object(pod)?;
    if object.type_ != spa::SPA_TYPE_OBJECT_ParamRoute {
        return None;
    }
    let (mut index, mut device, mut props, mut unavailable) = (None, None, None, false);
    for property in &object.properties {
        match (property.key, &property.value) {
            (spa::SPA_PARAM_ROUTE_index, Value::Int(value)) => index = Some(*value),
            (spa::SPA_PARAM_ROUTE_device, Value::Int(value)) => device = Some(*value),
            (spa::SPA_PARAM_ROUTE_props, Value::Object(object)) => props = props_of(object),
            (spa::SPA_PARAM_ROUTE_available, Value::Id(Id(value))) => {
                unavailable = *value == spa::SPA_PARAM_AVAILABILITY_no;
            }
            _ => {}
        }
    }
    Some(Route {
        index: index?,
        device: device?,
        props,
        unavailable,
    })
}

/// Reads one of a device's `EnumRoute` params. `None` when the pod isn't a route object or lacks
/// its devices.
pub(crate) fn route_choice(pod: &[u8]) -> Option<RouteChoice> {
    let object = object(pod)?;
    if object.type_ != spa::SPA_TYPE_OBJECT_ParamRoute {
        return None;
    }
    let (mut index, mut name, mut description) = (None, None, None);
    let (mut devices, mut unavailable) = (None, false);
    for property in &object.properties {
        match (property.key, &property.value) {
            (spa::SPA_PARAM_ROUTE_index, Value::Int(value)) => index = Some(*value),
            (spa::SPA_PARAM_ROUTE_name, Value::String(value)) => name = Some(value.clone()),
            (spa::SPA_PARAM_ROUTE_description, Value::String(value)) => {
                description = Some(value.clone());
            }
            (spa::SPA_PARAM_ROUTE_devices, Value::ValueArray(ValueArray::Int(value))) => {
                devices = Some(value.clone());
            }
            (spa::SPA_PARAM_ROUTE_available, Value::Id(Id(value))) => {
                unavailable = *value == spa::SPA_PARAM_AVAILABILITY_no;
            }
            _ => {}
        }
    }
    Some(RouteChoice {
        index,
        description: description.or_else(|| name.clone()),
        name,
        devices: devices?,
        unavailable,
    })
}

/// Reads one of a device's `EnumProfile` params. `None` when the pod isn't a profile object or
/// lacks its index or name.
pub(crate) fn profile_choice(pod: &[u8]) -> Option<ProfileChoice> {
    let object = object(pod)?;
    if object.type_ != spa::SPA_TYPE_OBJECT_ParamProfile {
        return None;
    }
    let (mut index, mut name, mut description, mut unavailable) = (None, None, None, false);
    for property in &object.properties {
        match (property.key, &property.value) {
            (spa::SPA_PARAM_PROFILE_index, Value::Int(value)) => index = Some(*value),
            (spa::SPA_PARAM_PROFILE_name, Value::String(value)) => name = Some(value.clone()),
            (spa::SPA_PARAM_PROFILE_description, Value::String(value)) => {
                description = Some(value.clone());
            }
            (spa::SPA_PARAM_PROFILE_available, Value::Id(Id(value))) => {
                unavailable = *value == spa::SPA_PARAM_AVAILABILITY_no;
            }
            _ => {}
        }
    }
    let name = name?;
    Some(ProfileChoice {
        index: index?,
        description: description.unwrap_or_else(|| name.clone()),
        name,
        unavailable,
    })
}

/// Reads a device's `Profile` param: the index of its active profile. `None` when the pod isn't a
/// profile object or lacks the index.
pub(crate) fn profile(pod: &[u8]) -> Option<i32> {
    let object = object(pod)?;
    if object.type_ != spa::SPA_TYPE_OBJECT_ParamProfile {
        return None;
    }
    object
        .properties
        .iter()
        .find_map(|property| match (property.key, &property.value) {
            (spa::SPA_PARAM_PROFILE_index, Value::Int(index)) => Some(*index),
            _ => None,
        })
}

fn change_object(change: &Change) -> Value {
    let linear = |volumes: &[f32]| {
        Value::ValueArray(ValueArray::Float(
            volumes.iter().copied().map(volume::to_linear).collect(),
        ))
    };
    let property = match change {
        Change::Volumes(volumes) => Property::new(spa::SPA_PROP_channelVolumes, linear(volumes)),
        Change::Mute(mute) => Property::new(spa::SPA_PROP_mute, Value::Bool(*mute)),
        Change::MonitorVolumes(volumes) => {
            Property::new(spa::SPA_PROP_monitorVolumes, linear(volumes))
        }
        Change::MonitorMute(mute) => Property::new(spa::SPA_PROP_monitorMute, Value::Bool(*mute)),
    };
    Value::Object(Object {
        type_: spa::SPA_TYPE_OBJECT_Props,
        id: spa::SPA_PARAM_Props,
        properties: vec![property],
    })
}

/// The bytes of `value`; `None` when the serializer refuses it.
fn serialize(value: &Value) -> Option<Vec<u8>> {
    PodSerializer::serialize(Cursor::new(Vec::new()), value)
        .ok()
        .map(|(cursor, _)| cursor.into_inner())
}

/// The `Props` param that applies `change` to a node.
pub(crate) fn props_write(change: &Change) -> Option<Vec<u8>> {
    serialize(&change_object(change))
}

/// The `Route` param that applies `change` to the route `index` of the card profile device
/// `device`, saved so the session manager restores it.
pub(crate) fn route_write(index: i32, device: i32, change: &Change) -> Option<Vec<u8>> {
    route_object(index, device, Some(change))
}

/// The `Route` param that makes the route `index` the one of the card profile device `device`,
/// with the volume and mute the route has, saved so the session manager restores it.
pub(crate) fn port_write(index: i32, device: i32) -> Option<Vec<u8>> {
    route_object(index, device, None)
}

fn route_object(index: i32, device: i32, change: Option<&Change>) -> Option<Vec<u8>> {
    let mut properties = vec![
        Property::new(spa::SPA_PARAM_ROUTE_index, Value::Int(index)),
        Property::new(spa::SPA_PARAM_ROUTE_device, Value::Int(device)),
    ];
    properties.extend(
        change.map(|change| Property::new(spa::SPA_PARAM_ROUTE_props, change_object(change))),
    );
    properties.push(Property::new(spa::SPA_PARAM_ROUTE_save, Value::Bool(true)));
    serialize(&Value::Object(Object {
        type_: spa::SPA_TYPE_OBJECT_ParamRoute,
        id: spa::SPA_PARAM_Route,
        properties,
    }))
}

/// The `Profile` param that makes the profile `index` the device's, saved so the session manager
/// restores it.
pub(crate) fn profile_write(index: i32) -> Option<Vec<u8>> {
    serialize(&Value::Object(Object {
        type_: spa::SPA_TYPE_OBJECT_ParamProfile,
        id: spa::SPA_PARAM_Profile,
        properties: vec![
            Property::new(spa::SPA_PARAM_PROFILE_index, Value::Int(index)),
            Property::new(spa::SPA_PARAM_PROFILE_save, Value::Bool(true)),
        ],
    }))
}

/// The writers' and the serializer's bytes, for tests that expect a pod.
#[cfg(test)]
mod bytes {
    use super::*;

    pub(super) fn serialize(value: &Value) -> Vec<u8> {
        super::serialize(value).unwrap()
    }

    pub(super) fn props_write(change: &Change) -> Vec<u8> {
        super::props_write(change).unwrap()
    }

    pub(super) fn route_write(index: i32, device: i32, change: &Change) -> Vec<u8> {
        super::route_write(index, device, change).unwrap()
    }

    pub(super) fn port_write(index: i32, device: i32) -> Vec<u8> {
        super::port_write(index, device).unwrap()
    }

    pub(super) fn profile_write(index: i32) -> Vec<u8> {
        super::profile_write(index).unwrap()
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    const FL: u32 = spa::SPA_AUDIO_CHANNEL_FL;
    const FR: u32 = spa::SPA_AUDIO_CHANNEL_FR;

    fn property(key: u32, value: Value) -> Property {
        Property::new(key, value)
    }

    /// The `Props` object of a null sink, as the private PipeWire of the headless session sends it,
    /// with a property the service doesn't read.
    fn node_props() -> Object {
        Object {
            type_: spa::SPA_TYPE_OBJECT_Props,
            id: spa::SPA_PARAM_Props,
            properties: vec![
                property(spa::SPA_PROP_volume, Value::Float(1.0)),
                property(spa::SPA_PROP_mute, Value::Bool(false)),
                property(
                    spa::SPA_PROP_channelVolumes,
                    Value::ValueArray(ValueArray::Float(vec![0.074_088, 0.074_088])),
                ),
                property(
                    spa::SPA_PROP_channelMap,
                    Value::ValueArray(ValueArray::Id(vec![Id(FL), Id(FR)])),
                ),
                property(spa::SPA_PROP_monitorMute, Value::Bool(false)),
                property(
                    spa::SPA_PROP_monitorVolumes,
                    Value::ValueArray(ValueArray::Float(vec![1.0, 1.0])),
                ),
            ],
        }
    }

    #[test]
    fn a_nodes_props_are_read() {
        let pod = bytes::serialize(&Value::Object(node_props()));
        assert_eq!(
            props(&pod),
            Some(Props {
                volumes: Some(vec![0.074_088, 0.074_088]),
                positions: Some(vec![FL, FR]),
                mute: Some(false),
                step: None,
                monitor_volumes: Some(vec![1.0, 1.0]),
                monitor_mute: Some(false),
            })
        );
    }

    #[test]
    fn props_without_volumes_read_as_empty() {
        let pod = bytes::serialize(&Value::Object(Object {
            type_: spa::SPA_TYPE_OBJECT_Props,
            id: spa::SPA_PARAM_Props,
            properties: vec![property(spa::SPA_PROP_volume, Value::Float(1.0))],
        }));
        assert_eq!(props(&pod), Some(Props::default()));
    }

    #[test]
    fn other_objects_and_garbage_are_not_props() {
        let route = bytes::serialize(&Value::Object(Object {
            type_: spa::SPA_TYPE_OBJECT_ParamRoute,
            id: spa::SPA_PARAM_Route,
            properties: vec![],
        }));
        assert_eq!(props(&route), None);
        assert_eq!(props(b"not a pod"), None);
        assert_eq!(props(&bytes::serialize(&Value::Int(3))), None);
    }

    #[test]
    fn a_pod_libspa_panics_on_is_skipped() {
        // a pointer of 12 bytes: libspa's deserializer knows only 4 and 8, and panics
        let mut pod = 20_u32.to_ne_bytes().to_vec();
        pod.extend_from_slice(&spa::SPA_TYPE_Pointer.to_ne_bytes());
        pod.extend_from_slice(&[0; 24]);
        assert_eq!(props(&pod), None);
        assert_eq!(route(&pod), None);
    }

    #[test]
    fn a_route_is_read_with_its_props() {
        let mut route_props = node_props();
        route_props
            .properties
            .push(property(spa::SPA_PROP_volumeStep, Value::Float(0.011)));
        let pod = bytes::serialize(&Value::Object(Object {
            type_: spa::SPA_TYPE_OBJECT_ParamRoute,
            id: spa::SPA_PARAM_Route,
            properties: vec![
                property(spa::SPA_PARAM_ROUTE_index, Value::Int(4)),
                property(
                    spa::SPA_PARAM_ROUTE_direction,
                    Value::Id(Id(spa::SPA_DIRECTION_OUTPUT)),
                ),
                property(spa::SPA_PARAM_ROUTE_device, Value::Int(1)),
                property(spa::SPA_PARAM_ROUTE_props, Value::Object(route_props)),
            ],
        }));
        let read = route(&pod).unwrap();
        assert_eq!((read.index, read.device), (4, 1));
        assert!(!read.unavailable);
        assert_eq!(read.props.unwrap().step, Some(0.011));
    }

    #[test]
    fn a_route_says_when_its_port_is_unplugged() {
        let route_with = |available| {
            bytes::serialize(&Value::Object(Object {
                type_: spa::SPA_TYPE_OBJECT_ParamRoute,
                id: spa::SPA_PARAM_Route,
                properties: vec![
                    property(spa::SPA_PARAM_ROUTE_index, Value::Int(4)),
                    property(spa::SPA_PARAM_ROUTE_device, Value::Int(1)),
                    property(spa::SPA_PARAM_ROUTE_available, Value::Id(Id(available))),
                ],
            }))
        };
        assert!(
            route(&route_with(spa::SPA_PARAM_AVAILABILITY_no))
                .unwrap()
                .unavailable
        );
        assert!(
            !route(&route_with(spa::SPA_PARAM_AVAILABILITY_yes))
                .unwrap()
                .unavailable
        );
        assert!(
            !route(&route_with(spa::SPA_PARAM_AVAILABILITY_unknown))
                .unwrap()
                .unavailable
        );
    }

    #[test]
    fn an_enumerated_route_names_its_devices_and_availability() {
        let choice = |available| {
            bytes::serialize(&Value::Object(Object {
                type_: spa::SPA_TYPE_OBJECT_ParamRoute,
                id: spa::SPA_PARAM_EnumRoute,
                properties: vec![
                    property(spa::SPA_PARAM_ROUTE_index, Value::Int(3)),
                    property(
                        spa::SPA_PARAM_ROUTE_devices,
                        Value::ValueArray(ValueArray::Int(vec![0, 2])),
                    ),
                    property(spa::SPA_PARAM_ROUTE_available, Value::Id(Id(available))),
                ],
            }))
        };
        assert_eq!(
            route_choice(&choice(spa::SPA_PARAM_AVAILABILITY_no)),
            Some(RouteChoice {
                index: Some(3),
                devices: vec![0, 2],
                unavailable: true,
                ..RouteChoice::default()
            })
        );
        assert!(
            !route_choice(&choice(spa::SPA_PARAM_AVAILABILITY_unknown))
                .unwrap()
                .unavailable
        );
    }

    #[test]
    fn an_enumerated_route_names_itself() {
        let choice = |description: Option<&str>| {
            let mut properties = vec![
                property(spa::SPA_PARAM_ROUTE_index, Value::Int(4)),
                property(
                    spa::SPA_PARAM_ROUTE_name,
                    Value::String("analog-output-headphones".into()),
                ),
                property(
                    spa::SPA_PARAM_ROUTE_devices,
                    Value::ValueArray(ValueArray::Int(vec![1])),
                ),
            ];
            properties.extend(description.map(|description| {
                property(
                    spa::SPA_PARAM_ROUTE_description,
                    Value::String(description.into()),
                )
            }));
            route_choice(&bytes::serialize(&Value::Object(Object {
                type_: spa::SPA_TYPE_OBJECT_ParamRoute,
                id: spa::SPA_PARAM_EnumRoute,
                properties,
            })))
            .unwrap()
        };
        let named = choice(Some("Headphones"));
        assert_eq!(named.index, Some(4));
        assert_eq!(named.name.as_deref(), Some("analog-output-headphones"));
        assert_eq!(named.description.as_deref(), Some("Headphones"));
        assert_eq!(
            choice(None).description.as_deref(),
            Some("analog-output-headphones")
        );
    }

    #[test]
    fn a_port_write_names_index_and_device_without_props() {
        let pod = bytes::port_write(4, 1);
        let read = route(&pod).unwrap();
        assert_eq!((read.index, read.device, read.props), (4, 1, None));
        let object = object(&pod).unwrap();
        assert!(object.properties.iter().any(|property| {
            property.key == spa::SPA_PARAM_ROUTE_save && property.value == Value::Bool(true)
        }));
    }

    #[test]
    fn a_route_without_device_is_refused() {
        let pod = bytes::serialize(&Value::Object(Object {
            type_: spa::SPA_TYPE_OBJECT_ParamRoute,
            id: spa::SPA_PARAM_Route,
            properties: vec![property(spa::SPA_PARAM_ROUTE_index, Value::Int(4))],
        }));
        assert_eq!(route(&pod), None);
    }

    #[test]
    fn a_volume_write_carries_the_cubes() {
        let pod = bytes::props_write(&Change::Volumes(vec![0.42, 0.5]));
        let written = props(&pod).unwrap();
        let volumes = written.volumes.unwrap();
        assert!((volumes[0] - 0.074_088).abs() < 1e-6);
        assert!((volumes[1] - 0.125).abs() < 1e-6);
        // never a channel map: PipeWire would take it as the node's new one
        assert_eq!(written.positions, None);
        assert_eq!(written.mute, None);
    }

    #[test]
    fn a_monitor_write_changes_only_the_monitor() {
        let written = props(&bytes::props_write(&Change::MonitorVolumes(vec![0.5, 0.5]))).unwrap();
        let volumes = written.monitor_volumes.unwrap();
        assert!((volumes[0] - 0.125).abs() < 1e-6);
        assert_eq!((written.volumes, written.mute), (None, None));

        let written = props(&bytes::props_write(&Change::MonitorMute(true))).unwrap();
        assert_eq!(written.monitor_mute, Some(true));
        assert_eq!((written.volumes, written.mute), (None, None));
    }

    #[test]
    fn a_route_write_names_index_and_device_and_is_saved() {
        let pod = bytes::route_write(4, 1, &Change::Mute(true));
        let Some(Object {
            type_, properties, ..
        }) = object(&pod)
        else {
            panic!("not an object")
        };
        assert_eq!(type_, spa::SPA_TYPE_OBJECT_ParamRoute);
        let value = |key| {
            properties
                .iter()
                .find(|property| property.key == key)
                .map(|property| property.value.clone())
        };
        assert_eq!(value(spa::SPA_PARAM_ROUTE_index), Some(Value::Int(4)));
        assert_eq!(value(spa::SPA_PARAM_ROUTE_device), Some(Value::Int(1)));
        assert_eq!(value(spa::SPA_PARAM_ROUTE_save), Some(Value::Bool(true)));
        let read = route(&pod).unwrap();
        assert_eq!(read.props.unwrap().mute, Some(true));
    }

    fn profile_object(id: u32, properties: Vec<Property>) -> Vec<u8> {
        bytes::serialize(&Value::Object(Object {
            type_: spa::SPA_TYPE_OBJECT_ParamProfile,
            id,
            properties,
        }))
    }

    #[test]
    fn an_enumerated_profile_names_its_index_description_and_availability() {
        let choice = |available| {
            profile_object(
                spa::SPA_PARAM_EnumProfile,
                vec![
                    property(spa::SPA_PARAM_PROFILE_index, Value::Int(1)),
                    property(
                        spa::SPA_PARAM_PROFILE_name,
                        Value::String("a2dp-sink".into()),
                    ),
                    property(
                        spa::SPA_PARAM_PROFILE_description,
                        Value::String("High Fidelity Playback (A2DP Sink)".into()),
                    ),
                    property(spa::SPA_PARAM_PROFILE_priority, Value::Int(40)),
                    property(spa::SPA_PARAM_PROFILE_available, Value::Id(Id(available))),
                ],
            )
        };
        assert_eq!(
            profile_choice(&choice(spa::SPA_PARAM_AVAILABILITY_no)),
            Some(ProfileChoice {
                index: 1,
                name: "a2dp-sink".into(),
                description: "High Fidelity Playback (A2DP Sink)".into(),
                unavailable: true,
            })
        );
        assert!(
            !profile_choice(&choice(spa::SPA_PARAM_AVAILABILITY_unknown))
                .unwrap()
                .unavailable
        );
    }

    #[test]
    fn a_profile_without_description_is_described_by_its_name() {
        let pod = profile_object(
            spa::SPA_PARAM_EnumProfile,
            vec![
                property(spa::SPA_PARAM_PROFILE_index, Value::Int(0)),
                property(spa::SPA_PARAM_PROFILE_name, Value::String("off".into())),
            ],
        );
        let read = profile_choice(&pod).unwrap();
        assert_eq!(read.description, "off");
        assert!(!read.unavailable);
    }

    #[test]
    fn an_enumerated_profile_without_index_or_name_is_refused() {
        let nameless = profile_object(
            spa::SPA_PARAM_EnumProfile,
            vec![property(spa::SPA_PARAM_PROFILE_index, Value::Int(0))],
        );
        let indexless = profile_object(
            spa::SPA_PARAM_EnumProfile,
            vec![property(
                spa::SPA_PARAM_PROFILE_name,
                Value::String("off".into()),
            )],
        );
        assert_eq!(profile_choice(&nameless), None);
        assert_eq!(profile_choice(&indexless), None);
        assert_eq!(profile_choice(&bytes::serialize(&Value::Int(1))), None);
    }

    #[test]
    fn the_profile_param_names_the_active_index() {
        let pod = profile_object(
            spa::SPA_PARAM_Profile,
            vec![
                property(spa::SPA_PARAM_PROFILE_index, Value::Int(2)),
                property(
                    spa::SPA_PARAM_PROFILE_name,
                    Value::String("headset-head-unit".into()),
                ),
            ],
        );
        assert_eq!(profile(&pod), Some(2));
        assert_eq!(
            profile(&bytes::route_write(4, 1, &Change::Mute(true))),
            None
        );
        assert_eq!(profile(b"not a pod"), None);
    }

    #[test]
    fn a_profile_write_names_the_index_and_is_saved() {
        let pod = bytes::profile_write(3);
        assert_eq!(profile(&pod), Some(3));
        let Some(Object {
            type_,
            id,
            properties,
        }) = object(&pod)
        else {
            panic!("not an object")
        };
        assert_eq!(type_, spa::SPA_TYPE_OBJECT_ParamProfile);
        assert_eq!(id, spa::SPA_PARAM_Profile);
        let saved = properties
            .iter()
            .find(|property| property.key == spa::SPA_PARAM_PROFILE_save)
            .map(|property| property.value.clone());
        assert_eq!(saved, Some(Value::Bool(true)));
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    /// A pod header with a type libspa knows and a size that is right, short or long, then bytes.
    fn pods() -> impl Strategy<Value = Vec<u8>> {
        (
            0_u32..24,
            vec(any::<u8>(), 0..48),
            prop_oneof![Just(None), any::<u32>().prop_map(Some)],
        )
            .prop_map(|(kind, body, size)| {
                let size = size.unwrap_or_else(|| u32::try_from(body.len()).unwrap_or(0));
                let mut pod = size.to_ne_bytes().to_vec();
                pod.extend_from_slice(&kind.to_ne_bytes());
                pod.extend(body);
                pod
            })
    }

    /// A valid pod with one byte changed.
    fn damaged_pods() -> impl Strategy<Value = Vec<u8>> {
        (0_usize..2, any::<usize>(), any::<u8>()).prop_map(|(which, at, byte)| {
            let mut pod = if which == 0 {
                bytes::route_write(3, 4, &Change::Volumes(vec![0.5, 0.25]))
            } else {
                bytes::props_write(&Change::Mute(true))
            };
            let at = at % pod.len().max(1);
            if let Some(slot) = pod.get_mut(at) {
                *slot = byte;
            }
            pod
        })
    }

    fn read_all(pod: &[u8]) {
        drop((
            props(pod),
            route(pod),
            route_choice(pod),
            profile_choice(pod),
            profile(pod),
        ));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn pods_of_any_bytes_are_read_or_refused(pod in vec(any::<u8>(), 0..128)) {
            read_all(&pod);
        }

        #[test]
        fn pods_with_a_known_type_are_read_or_refused(pod in pods()) {
            read_all(&pod);
        }

        #[test]
        fn a_pod_with_a_byte_changed_is_read_or_refused(pod in damaged_pods()) {
            read_all(&pod);
        }

        #[test]
        fn a_volume_written_is_read_back_linear(volumes in vec(0.0_f32..2.0, 0..8)) {
            let read = props(&bytes::props_write(&Change::Volumes(volumes.clone())))
                .and_then(|props| props.volumes);
            let linear: Vec<f32> = volumes.into_iter().map(volume::to_linear).collect();
            prop_assert_eq!(read, Some(linear));
        }

        #[test]
        fn a_profile_written_is_read_back(index: i32) {
            prop_assert_eq!(profile(&bytes::profile_write(index)), Some(index));
        }

        #[test]
        fn a_route_written_is_read_back(index: i32, device: i32, mute: bool) {
            let route = route(&bytes::route_write(index, device, &Change::Mute(mute)));
            prop_assert_eq!(route.as_ref().map(|route| route.index), Some(index));
            prop_assert_eq!(route.map(|route| route.device), Some(device));
        }
    }
}
