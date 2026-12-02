//! Controller credentials and online machine discovery. The receiver belongs to one picker
//! page: closing, leaving or replacing it discards late results, including errors.

use std::io::ErrorKind;
use std::sync::mpsc::{Receiver, channel};

use winc_connector::{GATEWAY, Machine};

use super::{App, Row, RowAction, RowIcon, Stage, Target, UserEvent, t};
use crate::app::TextField;
use crate::app::git::form::FormKind;
use crate::credentials;
use crate::layout::DialogPart;

pub(super) enum TokenChange {
    None,
    Save(String),
    Remove,
}

pub(crate) enum Discovery {
    Loading(Receiver<Self>),
    NoToken,
    Ready(Vec<Machine>),
    Failed(&'static str),
}

impl Discovery {
    fn fetch(change: TokenChange) -> Self {
        let token = match change {
            TokenChange::Remove => {
                return if credentials::forget_connector_token() {
                    Self::NoToken
                } else {
                    Self::Failed(t!("workspace-connector-delete-failed"))
                };
            }
            TokenChange::Save(token) if credentials::save_connector_token(&token) => token,
            TokenChange::Save(_) => return Self::Failed(t!("workspace-connector-save-failed")),
            TokenChange::None => match credentials::connector_token() {
                Ok(token) => token,
                Err(_) if credentials::available() => return Self::NoToken,
                Err(_) => return Self::Failed(t!("workspace-connector-store-unavailable")),
            },
        };
        // Never put raw gateway responses (or credentials) in notices or UI state.
        match winc_connector::clients(&token) {
            Ok(machines) => Self::Ready(machines),
            Err(error) => Self::Failed(match error.kind() {
                ErrorKind::InvalidInput | ErrorKind::PermissionDenied => {
                    t!("workspace-connector-auth-failed")
                }
                _ => t!("workspace-connector-discovery-failed"),
            }),
        }
    }

    pub(super) fn rows(&self, typed: &str) -> Vec<Row> {
        let needle = typed.trim().to_lowercase();
        let row = |title: &str, detail: &str, icon, action| Row {
            title: title.into(),
            detail: detail.into(),
            icon,
            action,
        };
        let mut rows = Vec::new();
        if matches!(self, Self::Loading(_)) {
            return rows;
        }
        if let Self::Ready(machines) = self {
            for machine in machines
                .iter()
                .filter(|m| m.name.to_lowercase().contains(&needle))
            {
                let target = Target::connector(&machine.name);
                let (detail, action) = if !machine.spawn {
                    let reason = t!("workspace-connector-update-agent");
                    (reason, RowAction::Unavailable(reason))
                } else if let Some(target) = target {
                    (
                        machine.system.as_str(),
                        RowAction::Host(target, machine.system.clone()),
                    )
                } else {
                    let reason = t!("workspace-connector-invalid-name");
                    (reason, RowAction::Unavailable(reason))
                };
                rows.push(row(&machine.name, detail, RowIcon::Host, action));
            }
        }
        if needle.is_empty() {
            if !matches!(self, Self::NoToken) {
                let detail = match self {
                    Self::Ready(machines) if machines.is_empty() => {
                        t!("workspace-connector-no-machines")
                    }
                    Self::Failed(reason) => reason,
                    _ => "",
                };
                rows.push(row(
                    t!("workspace-connector-refresh"),
                    detail,
                    RowIcon::Host,
                    RowAction::Refresh,
                ));
            }
            let set = if matches!(self, Self::NoToken) {
                t!("workspace-connector-set-token")
            } else {
                t!("workspace-connector-change-token")
            };
            rows.push(row(
                set,
                GATEWAY,
                RowIcon::Config,
                RowAction::Token { remove: false },
            ));
            if !matches!(self, Self::NoToken) {
                rows.push(row(
                    t!("workspace-connector-remove-token"),
                    "",
                    RowIcon::Config,
                    RowAction::Token { remove: true },
                ));
            }
        }
        rows
    }

    pub(super) fn message(&self, rows: &[Row]) -> Option<String> {
        rows.is_empty().then(|| {
            match self {
                Self::Loading(_) => t!("workspace-picker-remote-loading"),
                _ => t!("workspace-connector-no-match"),
            }
            .into()
        })
    }
}

impl App {
    pub(super) fn discover_connector(&mut self, change: TokenChange) {
        let (send, receive) = channel();
        self.show_remote_picker(Stage::Connector(Discovery::Loading(receive)));
        self.spawn_blocking_then(UserEvent::RemoteListed, move || {
            let _ = send.send(Discovery::fetch(change));
        });
    }

    pub(super) fn poll_connector_picker(&mut self) {
        let Some(list) = self.overlays.picker.remote.as_mut() else {
            return;
        };
        if let Stage::Connector(Discovery::Loading(receive)) = &list.stage
            && let Ok(result) = receive.try_recv()
        {
            list.stage = Stage::Connector(result);
            self.picker_refresh();
            self.relayout();
            self.request_redraw();
        }
    }

    pub(super) fn open_connector_token(&mut self, remove: bool) {
        let focus = if remove {
            DialogPart::Cancel
        } else {
            DialogPart::Branch
        };
        self.show_form_dialog(
            FormKind::ConnectorToken { remove },
            TextField::masked(),
            focus,
        );
    }

    pub(in crate::app) fn submit_connector_token(&mut self, remove: bool) {
        let Some(dialog) = &self.overlays.form_dialog else {
            return;
        };
        let change = if remove {
            TokenChange::Remove
        } else {
            TokenChange::Save(dialog.name.text().trim().to_owned())
        };
        self.close_form_dialog();
        self.discover_connector(change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_spawn_capable_machines_offer_a_connector_target() {
        let machine = |name: &str, spawn| Machine {
            name: name.into(),
            system: "linux".into(),
            spawn,
        };
        let machines =
            Discovery::Ready(vec![machine("worker-a", true), machine("worker-b", false)]);
        let rows = machines.rows("WORKER");
        assert_eq!(rows.len(), 2);
        assert!(
            matches!(&rows[0].action, RowAction::Host(t, system) if t.connector_name() == "worker-a" && system == "linux")
        );
        assert!(rows[0].hint().is_none());
        assert!(matches!(rows[1].action, RowAction::Unavailable(_)));
    }
}
