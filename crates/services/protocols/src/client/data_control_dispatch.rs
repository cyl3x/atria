use super::Client;

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

use std::sync::Arc;

use crate::data_control::{self, Offer, Source};

/// The dispatch of one family of data control protocols, `ext` or `wlr`: the two have the same
/// events and differ in their types.
macro_rules! data_control_dispatch {
    ($manager:ty, $device:ty, $device_event:ident, $offer:ty, $offer_event:ident, $source:ty,
     $source_event:ident, $variant:ident, $offer_opcode:path) => {
        wayland_client::delegate_noop!(Client: ignore $manager);

        impl Dispatch<$device, ()> for Client {
            event_created_child!(Client, $device, [
                $offer_opcode => ($offer, ()),
            ]);

            fn event(
                state: &mut Self,
                _proxy: &$device,
                event: $device_event::Event,
                _data: &(),
                _conn: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
                state.events.clipboard.count();
                match event {
                    $device_event::Event::DataOffer { id } => {
                        state.clipboard_offer(Offer::$variant(id));
                    }
                    $device_event::Event::Selection { id } => {
                        state.clipboard_selection(id.map(|offer| offer.id()));
                    }
                    // the primary selection isn't read: its offers are let go
                    $device_event::Event::PrimarySelection { id: Some(offer) } => {
                        if let Some(live) = &mut state.clipboard {
                            live.offers.remove(&offer.id());
                        }
                        offer.destroy();
                    }
                    $device_event::Event::Finished => {
                        if let Some(live) = &mut state.clipboard {
                            live.device = None;
                        }
                        state.refresh_clipboard();
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<$offer, ()> for Client {
            fn event(
                state: &mut Self,
                proxy: &$offer,
                event: $offer_event::Event,
                _data: &(),
                _conn: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
                state.events.clipboard.count();
                if let $offer_event::Event::Offer { mime_type } = event {
                    state.clipboard_mime(&proxy.id(), mime_type);
                }
            }
        }

        impl Dispatch<$source, Arc<[u8]>> for Client {
            fn event(
                state: &mut Self,
                proxy: &$source,
                event: $source_event::Event,
                bytes: &Arc<[u8]>,
                _conn: &Connection,
                _qh: &QueueHandle<Self>,
            ) {
                state.events.clipboard.count();
                match event {
                    $source_event::Event::Send { fd, .. } => {
                        let bytes = Arc::clone(bytes);
                        if let Some(live) = &mut state.clipboard {
                            data_control::spawn_write(&mut live.writes, fd, bytes);
                        }
                    }
                    $source_event::Event::Cancelled => {
                        proxy.destroy();
                        if let Some(live) = &mut state.clipboard
                            && matches!(&live.own, Some(Source::$variant(own)) if own.id() == proxy.id())
                        {
                            live.own = None;
                            state.release_idle_clipboard();
                        }
                    }
                    _ => {}
                }
            }
        }
    };
}

data_control_dispatch!(
    ExtDataControlManagerV1,
    ExtDataControlDeviceV1,
    ext_data_control_device_v1,
    ExtDataControlOfferV1,
    ext_data_control_offer_v1,
    ExtDataControlSourceV1,
    ext_data_control_source_v1,
    Ext,
    ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE
);

data_control_dispatch!(
    ZwlrDataControlManagerV1,
    ZwlrDataControlDeviceV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlOfferV1,
    zwlr_data_control_offer_v1,
    ZwlrDataControlSourceV1,
    zwlr_data_control_source_v1,
    Wlr,
    zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE
);
