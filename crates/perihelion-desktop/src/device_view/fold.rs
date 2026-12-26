//! Fold and unfold for a foldable Android emulator, as in T3 Code's
//! `DeviceAndroidFoldControls`.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::{AppContext as _, Context, Div, ParentElement as _, Task};
use perihelion_engine::{DeviceFold, Platform};

use super::DeviceView;

/// A device that is not ready yet is asked again.
const RETRY: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct Hinge {
    /// `None` until the device has answered.
    pub(super) fold: Option<DeviceFold>,
    moving: bool,
    /// The read or the change under way. Dropping it ends the retries.
    work: Option<Task<()>>,
}

impl DeviceView {
    /// Reads the posture: on open, and each time the stream changes size.
    pub(super) fn read_fold(&mut self, cx: &mut Context<Self>) {
        // A change under way answers with the new posture.
        if self.hinge.moving {
            return;
        }
        let Some(device) = self
            .device
            .clone()
            .filter(|device| device.platform == Platform::Android && !self.pooled(device))
        else {
            return;
        };
        let devices = self.devices.clone();
        self.hinge.work = Some(cx.spawn(async move |this, cx| {
            loop {
                let (devices, device) = (devices.clone(), device.clone());
                let read = cx.background_spawn(async move { devices.fold(&device, None) });
                if let Ok(fold) = read.await {
                    let _ = this.update(cx, |this, cx| {
                        this.hinge.fold = Some(fold);
                        cx.notify();
                    });
                    return;
                }
                cx.background_executor().timer(RETRY).await;
            }
        }));
    }

    fn move_hinge(&mut self, close: bool, cx: &mut Context<Self>) {
        if self.hinge.moving {
            return;
        }
        let Some(device) = self.device.clone() else {
            return;
        };
        let devices = self.devices.clone();
        self.hinge.moving = true;
        self.status = None;
        self.hinge.work = Some(cx.spawn(async move |this, cx| {
            let moved = cx
                .background_spawn(async move { devices.fold(&device, Some(close)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.hinge.moving = false;
                match moved {
                    Ok(fold) => this.hinge.fold = Some(fold),
                    Err(error) => this.status = Some((error.into(), true)),
                }
                // The hinge may have moved all the same, and what the stream
                // said meanwhile was not heard.
                this.read_fold(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The two buttons, on a device that says it folds.
    pub(super) fn fold_buttons(&self, header: Div, cx: &mut Context<Self>) -> Div {
        let Some(fold) = self.hinge.fold.filter(|fold| fold.supported) else {
            return header;
        };
        let off = self.busy.is_some() || self.hinge.moving;
        let button = |id, icon, label, close: bool, cx: &mut Context<Self>| {
            self.tool_button(id, icon, label)
                .selected(fold.closed == Some(close))
                .disabled(off)
                .on_click(cx.listener(move |this, _, _, cx| this.move_hinge(close, cx)))
        };
        header
            .child(button(
                "device-fold",
                IconName::FoldHorizontal,
                "Fold device",
                true,
                cx,
            ))
            .child(button(
                "device-unfold",
                IconName::UnfoldHorizontal,
                "Unfold device",
                false,
                cx,
            ))
    }
}
