//! The service on the actor runtime: an ask is answered with a picture decoded from a file in a
//! temporary directory, and the answer goes when nothing asks. Nothing of the machine's icon
//! theme or desktop entries is read.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use atria_core::actor::Demand;
use atria_core::definition::Length;
use atria_icons::{Contain, Icons, IconsConfig, Theme};
use atria_test_support::{Running, until};
use tokio::task::LocalSet;

#[tokio::test]
async fn a_picture_is_answered_while_it_is_asked_and_goes_with_its_ask() {
    LocalSet::new()
        .run_until(async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.png");
            image::RgbaImage::from_pixel(40, 20, image::Rgba([0, 255, 0, 255]))
                .save(&path)
                .unwrap();
            let mut running = Running::<Icons>::start(IconsConfig {
                applications: Vec::new(),
                home: None,
                theme: Theme::Named("hicolor".to_owned()),
            });
            let ask = Contain {
                path: path.display().to_string(),
                width: Length(8.0),
                height: Length(8.0),
                window_scale: 2.0,
            };
            running.mailbox.demand(Demand::default().query(ask.clone()));
            let snapshot = until(&mut running.snapshot, |snapshot| {
                snapshot
                    .answer_of(&ask)
                    .is_some_and(|answer| answer.0.is_some())
            })
            .await;
            let pixels = snapshot.answer_of(&ask).and_then(|answer| answer.0.clone());
            assert_eq!(
                pixels.map(|pixels| (pixels.width(), pixels.height())),
                Some((16, 8))
            );

            running.mailbox.demand(Demand::default());
            until(&mut running.snapshot, |snapshot| {
                snapshot.answer_of(&ask).is_none()
            })
            .await;
            running.shutdown().await;
        })
        .await;
}
