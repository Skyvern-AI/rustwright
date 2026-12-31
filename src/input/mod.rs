use super::*;
use actions::InputState;

pub(super) mod drag;

#[derive(Clone)]
pub(super) struct NativeKeyDescriptor {
    pub key: String,
    pub code: String,
    pub virtual_key: u32,
    pub location: u8,
    pub text: Option<String>,
    shifted: Option<(char, u32)>,
}

impl NativeKeyDescriptor {
    fn shift(&mut self) {
        if let Some((ch, vk)) = self.shifted.take() {
            self.key = ch.to_string();
            self.text = Some(self.key.clone());
            self.virtual_key = vk;
        }
    }
}

const SHIFTED_DIGITS: &str = ")!@#$%^&*(";
const PUNCTUATION: &[(&str, char, char, u32)] = &[
    ("Backquote", '`', '~', 192),
    ("Minus", '-', '_', 189),
    ("Equal", '=', '+', 187),
    ("BracketLeft", '[', '{', 219),
    ("BracketRight", ']', '}', 221),
    ("Backslash", '\\', '|', 220),
    ("Semicolon", ';', ':', 186),
    ("Quote", '\'', '"', 222),
    ("Comma", ',', '<', 188),
    ("Period", '.', '>', 190),
    ("Slash", '/', '?', 191),
];

pub(super) fn native_key_descriptor(
    key: &str,
    platform: BrowserKeyboardPlatform,
) -> RwResult<NativeKeyDescriptor> {
    let key = if key == "ControlOrMeta" {
        platform.primary_modifier()
    } else {
        key
    };
    let named = match key {
        "Alt" | "AltLeft" => Some(("Alt", "AltLeft", 18, 1)),
        "AltRight" => Some(("Alt", "AltRight", 18, 2)),
        "Backspace" => Some(("Backspace", "Backspace", 8, 0)),
        "CapsLock" => Some(("CapsLock", "CapsLock", 20, 0)),
        "ContextMenu" => Some(("ContextMenu", "ContextMenu", 93, 0)),
        "Control" | "ControlLeft" => Some(("Control", "ControlLeft", 17, 1)),
        "ControlRight" => Some(("Control", "ControlRight", 17, 2)),
        "Delete" => Some(("Delete", "Delete", 46, 0)),
        "End" => Some(("End", "End", 35, 0)),
        "Enter" | "\n" | "\r" => Some(("Enter", "Enter", 13, 0)),
        "Escape" => Some(("Escape", "Escape", 27, 0)),
        "Home" => Some(("Home", "Home", 36, 0)),
        "Insert" => Some(("Insert", "Insert", 45, 0)),
        "Meta" | "MetaLeft" => Some(("Meta", "MetaLeft", 91, 1)),
        "MetaRight" => Some(("Meta", "MetaRight", 92, 2)),
        "NumLock" => Some(("NumLock", "NumLock", 144, 0)),
        "AltGraph" => Some(("AltGraph", "AltGraph", 225, 0)),
        "AudioVolumeMute" => Some(("AudioVolumeMute", "AudioVolumeMute", 173, 0)),
        "AudioVolumeDown" => Some(("AudioVolumeDown", "AudioVolumeDown", 174, 0)),
        "AudioVolumeUp" => Some(("AudioVolumeUp", "AudioVolumeUp", 175, 0)),
        "MediaTrackNext" => Some(("MediaTrackNext", "MediaTrackNext", 176, 0)),
        "MediaTrackPrevious" => Some(("MediaTrackPrevious", "MediaTrackPrevious", 177, 0)),
        "MediaPlayPause" => Some(("MediaPlayPause", "MediaPlayPause", 179, 0)),
        "Pause" => Some(("Pause", "Pause", 19, 0)),
        "PageDown" => Some(("PageDown", "PageDown", 34, 0)),
        "PageUp" => Some(("PageUp", "PageUp", 33, 0)),
        "PrintScreen" => Some(("PrintScreen", "PrintScreen", 44, 0)),
        "ScrollLock" => Some(("ScrollLock", "ScrollLock", 145, 0)),
        "Shift" | "ShiftLeft" => Some(("Shift", "ShiftLeft", 16, 1)),
        "ShiftRight" => Some(("Shift", "ShiftRight", 16, 2)),
        "Tab" => Some(("Tab", "Tab", 9, 0)),
        "ArrowDown" => Some(("ArrowDown", "ArrowDown", 40, 0)),
        "ArrowLeft" => Some(("ArrowLeft", "ArrowLeft", 37, 0)),
        "ArrowRight" => Some(("ArrowRight", "ArrowRight", 39, 0)),
        "ArrowUp" => Some(("ArrowUp", "ArrowUp", 38, 0)),
        " " | "Space" => Some((" ", "Space", 32, 0)),
        "Numpad0" => Some(("Insert", "Numpad0", 45, 3)),
        "Numpad1" => Some(("End", "Numpad1", 35, 3)),
        "Numpad2" => Some(("ArrowDown", "Numpad2", 40, 3)),
        "Numpad3" => Some(("PageDown", "Numpad3", 34, 3)),
        "Numpad4" => Some(("ArrowLeft", "Numpad4", 37, 3)),
        "Numpad5" => Some(("Clear", "Numpad5", 12, 3)),
        "Numpad6" => Some(("ArrowRight", "Numpad6", 39, 3)),
        "Numpad7" => Some(("Home", "Numpad7", 36, 3)),
        "Numpad8" => Some(("ArrowUp", "Numpad8", 38, 3)),
        "Numpad9" => Some(("PageUp", "Numpad9", 33, 3)),
        "NumpadAdd" => Some(("+", "NumpadAdd", 107, 3)),
        "NumpadSubtract" => Some(("-", "NumpadSubtract", 109, 3)),
        "NumpadMultiply" => Some(("*", "NumpadMultiply", 106, 3)),
        "NumpadDivide" => Some(("/", "NumpadDivide", 111, 3)),
        "NumpadDecimal" => Some(("Delete", "NumpadDecimal", 46, 3)),
        "NumpadEnter" => Some(("Enter", "NumpadEnter", 13, 3)),
        _ => None,
    };
    if let Some((name, code, virtual_key, location)) = named {
        let shifted = match code.strip_prefix("Numpad") {
            Some("Decimal") => Some(('.', 110)),
            Some(d) if d.len() == 1 => Some((
                d.as_bytes()[0] as char,
                96 + u32::from(d.as_bytes()[0] - b'0'),
            )),
            _ => None,
        };
        return Ok(NativeKeyDescriptor {
            key: name.into(),
            code: code.into(),
            virtual_key,
            location,
            shifted,
            text: match name {
                "Enter" => Some("\r".into()),
                _ if name.len() == 1 => Some(name.into()),
                _ => None,
            },
        });
    }
    let invalid = || RwError::InvalidInput(format!("unsupported key: {key}"));
    if let Some(n) = key.strip_prefix('F').and_then(|v| v.parse::<u32>().ok()) {
        if (1..=12).contains(&n) && key == format!("F{n}") {
            return Ok(NativeKeyDescriptor {
                key: key.into(),
                code: key.into(),
                virtual_key: 111 + n,
                location: 0,
                text: None,
                shifted: None,
            });
        }
    }
    // Only physical codes follow a held Shift. A literal already specifies the character.
    let literal = key.chars().next().filter(|_| key.len() == 1);
    let physical = |prefix: &str| {
        key.strip_prefix(prefix)
            .filter(|s| s.len() == 1)
            .map(|s| s.as_bytes()[0] as char)
    };
    let (code, normal, shifted, vk) = if let Some(c) = literal
        .filter(char::is_ascii_alphabetic)
        .or_else(|| physical("Key").filter(char::is_ascii_uppercase))
    {
        let upper = c.to_ascii_uppercase();
        (
            format!("Key{upper}"),
            c.to_ascii_lowercase(),
            upper,
            u32::from(upper),
        )
    } else if let Some(c) = literal
        .or_else(|| physical("Digit"))
        .filter(char::is_ascii_digit)
    {
        let shift = SHIFTED_DIGITS.as_bytes()[(c as u8 - b'0') as usize] as char;
        (format!("Digit{c}"), c, shift, u32::from(c))
    } else if let Some(index) = literal.and_then(|c| SHIFTED_DIGITS.find(c)) {
        let digit = b'0' + index as u8;
        (
            format!("Digit{index}"),
            digit as char,
            SHIFTED_DIGITS.as_bytes()[index] as char,
            u32::from(digit),
        )
    } else {
        let &(code, plain, shift, vk) = PUNCTUATION
            .iter()
            .find(|&&(code, a, b, _)| key == code || literal == Some(a) || literal == Some(b))
            .ok_or_else(invalid)?;
        (code.into(), plain, shift, vk)
    };
    let text = literal.unwrap_or(normal).to_string();
    Ok(NativeKeyDescriptor {
        key: text.clone(),
        code,
        virtual_key: vk,
        location: 0,
        text: Some(text),
        shifted: literal.is_none().then_some((shifted, vk)),
    })
}

pub(super) fn native_modifier_mask(key: &str) -> Option<i64> {
    match key {
        "Alt" | "AltLeft" | "AltRight" => Some(1),
        "Control" | "ControlLeft" | "ControlRight" => Some(2),
        "Meta" | "MetaLeft" | "MetaRight" => Some(4),
        "Shift" | "ShiftLeft" | "ShiftRight" => Some(8),
        _ => None,
    }
}

pub(super) fn native_key_event_params(
    descriptor: &NativeKeyDescriptor,
    event_type: &str,
    modifiers: i64,
) -> Value {
    let mut params = json!({
        "type": event_type,
        "key": descriptor.key,
        "code": descriptor.code,
        "modifiers": modifiers,
        "windowsVirtualKeyCode": descriptor.virtual_key,
        "nativeVirtualKeyCode": descriptor.virtual_key,
        "location": descriptor.location,
    });
    if descriptor.location == 3 {
        params["isKeypad"] = Value::Bool(true);
    }
    if event_type == "keyDown" {
        if let Some(text) = &descriptor.text {
            params["text"] = Value::String(text.clone());
            params["unmodifiedText"] = Value::String(text.clone());
        }
    }
    params
}

/// Return the Chromium editing command that accompanies a platform select-all chord.
///
/// macOS uses Command (`Meta+A`); Windows and Linux use `Control+A`. Modifier flags
/// alone do not ask Chromium to perform the editing operation, so the command must be
/// present on the base raw-key-down event.
fn native_editing_commands(
    descriptor: &NativeKeyDescriptor,
    modifiers: i64,
    platform: BrowserKeyboardPlatform,
) -> Option<Value> {
    (descriptor.key.eq_ignore_ascii_case("a") && modifiers == platform.primary_mask())
        .then(|| json!(["selectAll"]))
}

pub(super) struct KeyChord {
    pub modifiers: Vec<(NativeKeyDescriptor, i64)>,
    pub base: NativeKeyDescriptor,
}

// Validate the whole chord before focus or the first keydown.
pub(super) fn parse_key_chord(key: &str, platform: BrowserKeyboardPlatform) -> RwResult<KeyChord> {
    let parts = if let Some(prefix) = key.strip_suffix("++") {
        prefix.split('+').chain(["+"]).collect::<Vec<_>>()
    } else if key == "+" {
        vec![key]
    } else {
        key.split('+').collect()
    };
    if parts.iter().any(|part| part.is_empty()) {
        return Err(RwError::InvalidInput(format!("unsupported key: {key}")));
    }
    let (modifier_names, base_name) = parts.split_at(parts.len().saturating_sub(1));
    let base_name = base_name
        .first()
        .copied()
        .ok_or_else(|| RwError::InvalidInput("key must not be empty".to_string()))?;
    let mut modifiers: Vec<(NativeKeyDescriptor, i64)> = Vec::new();
    for modifier_name in modifier_names {
        let resolved_name = if *modifier_name == "ControlOrMeta" {
            platform.primary_modifier()
        } else {
            modifier_name
        };
        let mask = native_modifier_mask(resolved_name).ok_or_else(|| {
            RwError::InvalidInput(format!("unsupported key modifier: {modifier_name}"))
        })?;
        let descriptor = native_key_descriptor(resolved_name, platform)?;
        // Bound cleanup by physical codes, keeping left and right distinct.
        if modifiers
            .iter()
            .any(|(held, _)| held.code == descriptor.code)
        {
            continue;
        }
        modifiers.push((descriptor, mask));
    }
    let mut base = native_key_descriptor(base_name, platform)?;
    if modifiers.iter().any(|(_, mask)| *mask == 8) {
        base.shift();
    }
    Ok(KeyChord { modifiers, base })
}

fn down_params(
    state: &InputState,
    key: &NativeKeyDescriptor,
    mask: i64,
    platform: BrowserKeyboardPlatform,
) -> Value {
    let kind = if key.text.is_some() && mask & 7 == 0 {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    let mut params = native_key_event_params(key, kind, mask);
    if state.keys.contains_key(&key.code) {
        params["autoRepeat"] = json!(true);
    }
    if let Some(commands) = native_editing_commands(key, mask, platform) {
        params["commands"] = commands;
    }
    params
}

impl InputState {
    fn check_keys(&self) -> RwResult<()> {
        if self.uncertain_key.is_some() {
            return Err(RwError::Message(
                "Keyboard input state is uncertain after an unconfirmed key event".into(),
            ));
        }
        Ok(())
    }

    #[cfg(any(feature = "python", test))]
    pub(crate) fn record_key(
        &mut self,
        key: NativeKeyDescriptor,
        down: bool,
        modifiers: i64,
        commitment: InputActionCommitment,
    ) {
        if !commitment.is_committed() {
            return;
        }
        if commitment == InputActionCommitment::WrittenUnconfirmed {
            self.uncertain_key.get_or_insert_with(|| key.code.clone());
        } else if !down && self.uncertain_key.as_ref() == Some(&key.code) {
            self.uncertain_key = None;
        }
        self.modifiers = modifiers;
        if down {
            self.keys.insert(key.code, key.key);
        } else {
            self.keys.remove(&key.code);
        }
    }

    fn release_key(&mut self, key: &NativeKeyDescriptor) -> Value {
        self.keys.remove(&key.code);
        self.modifiers &= !native_modifier_mask(&key.key).unwrap_or(0);
        native_key_event_params(key, "keyUp", self.modifiers)
    }

    #[cfg(feature = "python")]
    pub async fn keyboard_event(
        &mut self,
        page: &PageInner,
        action: &str,
        value: &str,
        timeout: Duration,
    ) -> RwResult<()> {
        let client = &page.browser.client;
        let session = &page.session_id;
        if action != "up" {
            self.check_keys()?;
        }
        if action == "insertText" {
            let result = client
                .send_with_write_status(
                    "Input.insertText",
                    json!({"text":value}),
                    Some(session),
                    timeout,
                )
                .await;
            return resolve_input_action_send(result, action).result;
        }
        let platform = page.browser.keyboard_platform.get();
        let mut key = native_key_descriptor(value, platform)?;
        if self.modifiers & 8 != 0 {
            key.shift();
        }
        let down = action == "down";
        let mask = native_modifier_mask(&key.key).unwrap_or(0);
        let modifiers = if down {
            self.modifiers | mask
        } else {
            self.modifiers & !mask
        };
        let params = if down {
            if key.code == "Escape" && self.cancel_drag(client, session, timeout).await? {
                self.keys.insert(key.code, key.key);
                return Ok(());
            }
            down_params(self, &key, modifiers, platform)
        } else {
            native_key_event_params(&key, "keyUp", modifiers)
        };
        let result = resolve_input_action_send(
            client
                .send_with_write_status("Input.dispatchKeyEvent", params, Some(session), timeout)
                .await,
            action,
        );
        self.record_key(key, down, modifiers, result.commitment);
        result.result
    }

    pub async fn press(
        &mut self,
        client: &CdpClient,
        session: &str,
        chord: KeyChord,
        delay: Option<Duration>,
        deadline: OperationDeadline,
        policy: InputDispatchPolicy,
        cancel: Option<&CancelToken>,
        platform: BrowserKeyboardPlatform,
    ) -> RwResult<()> {
        self.check_keys()?;
        let KeyChord {
            modifiers,
            mut base,
        } = chord;
        if self.modifiers & 8 != 0 {
            base.shift();
        }
        let timeout = || input_transport_timeout(deadline, policy);
        timeout()?;
        dispatch_committed_physical_action(cancel, async {
            let mut attempted = Vec::new();
            let mut cleanup = Vec::new();
            let result = async {
                for (key, mask) in &modifiers {
                    let budget = timeout()?;
                    self.modifiers |= *mask;
                    let params = down_params(self, key, self.modifiers, platform);
                    self.keys.insert(key.code.clone(), key.key.clone());
                    attempted.push(key);
                    client
                        .send("Input.dispatchKeyEvent", params, Some(session), budget)
                        .await?;
                }
                let budget = timeout()?;
                let cancelled_drag =
                    base.code == "Escape" && self.cancel_drag(client, session, budget).await?;
                self.modifiers |= native_modifier_mask(&base.key).unwrap_or(0);
                let params = down_params(self, &base, self.modifiers, platform);
                let up = self.release_key(&base);
                let release = client.send(
                    "Input.dispatchKeyEvent",
                    up,
                    Some(session),
                    KEY_RELEASE_CLEANUP_TIMEOUT,
                );
                let down = async {
                    if cancelled_drag {
                        return Ok(());
                    }
                    let outcome = client
                        .send_with_write_status(
                            "Input.dispatchKeyEvent",
                            params,
                            Some(session),
                            budget,
                        )
                        .await;
                    resolve_input_action_send(outcome, "key-down").result
                };
                // Poll down first so both writes enter the transport in order.
                let (result, released) = if delay.is_none_or(|d| d.is_zero()) {
                    tokio::join!(biased; down, release)
                } else {
                    let result = down.await;
                    if result.is_ok() {
                        let _ = wait_input_delay(delay, deadline, policy).await;
                    }
                    (result, release.await)
                };
                if let Err(error) = released {
                    cleanup.push(error);
                }
                result
            }
            .await;
            for key in attempted.into_iter().rev() {
                let params = self.release_key(key);
                if let Err(error) = client
                    .send(
                        "Input.dispatchKeyEvent",
                        params,
                        Some(session),
                        KEY_RELEASE_CLEANUP_TIMEOUT,
                    )
                    .await
                {
                    cleanup.push(error);
                }
            }
            committed_key_dispatch_result(result, cleanup)
        })
        .await
    }

    #[cfg(any(feature = "python", test))]
    pub async fn type_direct(
        &mut self,
        client: &CdpClient,
        session: &str,
        text: &str,
        delay: Option<Duration>,
        transport_timeout: Duration,
        platform: BrowserKeyboardPlatform,
        cancel: Option<&CancelToken>,
    ) -> RwResult<()> {
        for character in text.chars() {
            self.type_char(
                client,
                session,
                character,
                delay,
                OperationDeadline::new(transport_timeout),
                InputDispatchPolicy::Direct { transport_timeout },
                platform,
                cancel,
            )
            .await?;
        }
        Ok(())
    }

    pub async fn type_char(
        &mut self,
        client: &CdpClient,
        session: &str,
        character: char,
        delay: Option<Duration>,
        deadline: OperationDeadline,
        policy: InputDispatchPolicy,
        platform: BrowserKeyboardPlatform,
        cancel: Option<&CancelToken>,
    ) -> RwResult<()> {
        self.check_keys()?;
        ensure_not_cancelled(cancel)?;
        let text = character.to_string();
        if let Ok(chord) = parse_key_chord(&text, platform) {
            // Finish key-up without committing the whole typing request.
            return self
                .press(
                    client, session, chord, delay, deadline, policy, None, platform,
                )
                .await;
        }
        cancelable(cancel.cloned(), wait_input_delay(delay, deadline, policy)).await?;
        let timeout = input_transport_timeout(deadline, policy)?;
        ensure_not_cancelled(cancel)?;
        let outcome = client
            .send_with_write_status(
                "Input.insertText",
                json!({"text":text}),
                Some(session),
                timeout,
            )
            .await;
        resolve_input_action_send(outcome, "insertText").result
    }
}

pub(super) const FOCUS: &str = r#"if (strict && matches.length > 1) return matches.length;
if (!el) return null;
if (!el.isConnected) throw new Error('Element is not attached to the DOM');
if (el.nodeType !== 1) throw new Error('Node is not an element');
const active = el.getRootNode().activeElement;
const focused = active === el && el.ownerDocument.hasFocus();
if (!focused && el.isContentEditable) active?.blur?.();
el.focus();
el.focus();
if (reset && !focused && el.nodeName === 'INPUT') {
    try { el.setSelectionRange(0, 0); } catch {}
}
return true;"#;
