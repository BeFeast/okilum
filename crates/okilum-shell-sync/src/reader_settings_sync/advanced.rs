use super::*;
use okilum_shell_kit::wrapped_label::wrapped_label;
impl SyncSettings {
    pub(super) fn render_advanced(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = brand::palette(cx);
        let mut content = v_flex().gap_4().child(crate::reader_sync_help::entry());
        #[cfg(target_os = "linux")]
        if !self.runtimes.is_empty() {
            content = content.child(div().text_base().child("Sync connection"));
            if !self.runtimes.iter().any(|r| r.selected) {
                content = content.child(div().text_sm().child("Existing Syncthing found. Choose a connection explicitly before pairing; Okilum will keep its lifecycle unchanged."));
            }
            for (index, runtime) in self.runtimes.iter().enumerate() {
                let path = runtime.identity.config_file.clone();
                let in_use = self
                    .snapshot
                    .as_ref()
                    .is_some_and(linux_runtime::connection_in_use);
                let preparing = self.snapshot.as_ref().is_some_and(|s| s.preparing);
                let same_saved_device = self.runtimes.iter().any(|saved| {
                    saved.availability == linux_runtime::Availability::Moved
                        && saved.identity.device_id == runtime.identity.device_id
                        && saved.identity.certificate_hash == runtime.identity.certificate_hash
                });
                let label = match &runtime.availability {
                    linux_runtime::Availability::Moved => "Saved connection moved",
                    linux_runtime::Availability::Unavailable => "Unavailable",
                    linux_runtime::Availability::Unsupported { version } => {
                        let _ = version;
                        "Unsupported version"
                    }
                    linux_runtime::Availability::Selectable if runtime.selected => "Selected",
                    linux_runtime::Availability::Selectable => "Use connection",
                };
                let note = match &runtime.availability {
                    linux_runtime::Availability::Moved => Some(
                        "This saved file is gone. Choose the matching connection below."
                            .to_string(),
                    ),
                    linux_runtime::Availability::Unsupported { version } => Some(format!(
                        "Syncthing {version} cannot be selected. Check again after v2.1.6 or v2.1.7."
                    )),
                    linux_runtime::Availability::Unavailable
                    | linux_runtime::Availability::Selectable => None,
                };
                let selectable = runtime.availability == linux_runtime::Availability::Selectable;
                content = content.child(
                    h_flex()
                        .gap_2()
                        .child(div().text_sm().child(format!(
                            "{}…{} · {}",
                            runtime
                                .identity
                                .device_id
                                .chars()
                                .take(7)
                                .collect::<String>(),
                            runtime
                                .identity
                                .device_id
                                .chars()
                                .rev()
                                .take(7)
                                .collect::<String>()
                                .chars()
                                .rev()
                                .collect::<String>(),
                            presentation::vault_count(runtime.folders)
                        )))
                        .when_some(note, |row, note| row.child(div().text_sm().child(note)))
                        .child(
                            Button::new(("sync-select-runtime", index))
                                .label(label)
                                .disabled(linux_runtime::use_connection_disabled(
                                    self.locked(),
                                    selectable,
                                    runtime.selected,
                                    preparing,
                                    in_use,
                                    same_saved_device,
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run(Operation::SelectConnection(path.clone()), cx)
                                })),
                        ),
                );
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(runtime) = self.runtimes.iter().find(|r| r.selected) {
            if let Some(network) = &runtime.network {
                content = content
                    .child(div().text_base().child("Connections on this computer"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(network.description()),
                    );
                if runtime.managed {
                    let identity = runtime.identity.clone();
                    content = content.child(
                        v_flex().gap_2()
                            .child(h_flex().gap_2()
                                .child("Only local network and VPN")
                                .child(div().debug_selector(|| "sync-network-local-only".into()).child(
                                    gpui_component::switch::Switch::new("sync-network-local-only")
                                        .accessibility_label("Only local network and VPN")
                                        .checked(network.local_only())
                                        .disabled(self.locked())
                                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                            use okilum_sync_controller::network_policy::Policy;
                                            this.run(Operation::Network(identity.clone(), if *checked {
                                                Policy::LocalNetworkAndVpn
                                            } else { Policy::PublicDiscoveryAndRelays }), cx);
                                        })))))
                            .child(div().text_sm().text_color(p.text_muted).child(
                                "Applies to every vault using this connection on this computer. When off, public services help your computers find and reach each other. Files stay encrypted between your computers. Turn on to stop public discovery, relays and router address lookup."))
                            .child(div().text_sm().text_color(p.text_muted).child(
                                "Pair new computers on the same local network first."))
                            .child(Button::new("sync-update-runtime-advanced")
                                .label("Update Sync runtime")
                                .disabled(self.locked())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run(Operation::ReconcileManaged, cx)
                                }))));
                } else {
                    content = content.child(div().text_sm().text_color(p.text_muted).child(
                        "Your existing Syncthing controls these settings. Change them in Syncthing; Okilum leaves its network options unchanged."));
                }
            }
        }
        content = content.child(
            v_flex().gap_2()
                .child("Servers and other Syncthing apps")
                .child(div().text_sm().text_color(p.text_muted).child(
                    "No server is required. For a plain Syncthing peer, share this vault in Syncthing, then edit the trusted sharing computer → Advanced → Introducer. Leave Skip Introduction Removals off. New computers sharing the vault can then connect without repeated server setup. Devices added manually still need manual removal; a removed computer keeps its files."))
                .child(div().text_sm().text_color(p.text_muted).child(
                    "On a Linux server, okilum sync serve runs without a window. Use okilum sync invite as the same user to pair through the running service. See Help for the setup guide.")),
        );
        content = content.child(v_flex().gap_2()
            .child("Already syncing this vault with Syncthing?")
            .child(div().text_sm().text_color(p.text_muted)
                .child("Choose the existing local vault to inspect its connection, then explicitly allow Okilum to use it."))
            .child(Button::new("sync-inspect-existing")
                                        .debug_selector(|| "sync-inspect-existing".into()).label("Choose existing synced vault").ghost().disabled(self.locked())
                .on_click(cx.listener(|this, _, _, cx| this.choose_folder(None, cx)))));
        #[cfg(target_os = "linux")]
        {
            let mut roots: Vec<_> = self
                .snapshot
                .as_ref()
                .map(|s| s.attached.iter().map(|v| v.path.clone()).collect())
                .unwrap_or_default();
            let readers = crate::hooks::open_vaults(cx);
            roots.extend(
                readers
                    .iter()
                    .map(|r| r.vault_root.clone())
                    .filter(|r| !r.as_os_str().is_empty()),
            );
            roots.sort();
            roots.dedup();
            content = content.child(div().text_base().child("Conflicts"));
            for root in roots {
                if !self.conflicts.contains_key(&root) {
                    let owner = readers.iter().find(|r| r.vault_root == root);
                    let state = owner
                        .and_then(|r| r.session_directory.clone())
                        .map(Ok)
                        .unwrap_or_else(|| reader_ui_state::state_directory(cx));
                    if let Ok(state) = state {
                        let view = cx.new(|cx| {
                            crate::reader_sync_conflicts::InventoryView::new(
                                root.clone(),
                                state,
                                None,
                                cx,
                            )
                        });
                        self.conflicts.insert(root.clone(), view);
                    }
                }
                if let Some(view) = self.conflicts.get(&root) {
                    content = content.child(view.clone());
                }
            }
        }
        content.into_any_element()
    }
    pub(super) fn render_existing_connection(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(vault) = &self.inspected else {
            return div().into_any_element();
        };
        let approved = vault.clone();
        let p = brand::palette(cx);
        v_flex().w_full().min_w_0().gap_3()
            .child(vault.label.clone())
            .child(div().w_full().whitespace_normal().text_sm().text_color(p.text_muted).child(wrapped_label("sync-vault-path", presentation::vault_path(&vault.path))))
            .child(div().text_sm().child("This folder already uses Syncthing. Allow Okilum to share it with your approved computers using that connection."))
            .child(h_flex().gap_2()
                .child(Button::new("sync-consent-existing")
                    .debug_selector(|| "sync-consent-existing".into()).primary().label("Use this connection").disabled(self.locked())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.inspected = None;
                        this.presentation.wizard = None;
                        this.run(Operation::Consent(Box::new(approved.clone())), cx);
                    })))
                .child(Button::new("sync-dismiss-existing")
                    .debug_selector(|| "sync-dismiss-existing".into()).ghost().label("Cancel").disabled(self.locked())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inspected = None;
                        this.presentation.wizard = None;
                        cx.notify();
                    }))))
            .into_any_element()
    }
    pub(super) fn render_local_vaults(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = brand::palette(cx);
        let mut content = v_flex().gap_2();
        {
            let mut vaults = self.vaults.clone();
            for reader in crate::hooks::open_vaults(cx) {
                if !reader.single_file && !vaults.contains(&reader.vault_root) {
                    vaults.push(reader.vault_root);
                }
            }
            if vaults.is_empty() {
                content = content.child(
                    div()
                        .text_sm()
                        .child("Open a vault to share it with your other computers."),
                );
            }
            for (index, path) in vaults.into_iter().enumerate() {
                let attached = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.attached.iter().find(|v| v.path == path));
                if attached.is_some() {
                    continue;
                }
                let shared = self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.shared.contains(&path));
                let label = if shared {
                    "Shared with approved computers"
                } else if attached.is_some() {
                    "Sync connected"
                } else {
                    "Share with my computers"
                };
                content = content.child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(destination_name(
                                    path.file_name().and_then(|n| n.to_str()).unwrap_or("Vault"),
                                )),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.text_muted)
                                .child(presentation::vault_path(&path)),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.text_muted)
                                .child("Only on this computer"),
                        )
                        .child(
                            Button::new(("sync-share-vault", index))
                                .debug_selector(move || format!("sync-share-vault-{index}"))
                                .label(label)
                                .disabled(self.locked() || attached.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run(Operation::Share(path.clone()), cx)
                                })),
                        ),
                );
            }
        }
        content.into_any_element()
    }
}
