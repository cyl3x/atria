# The `@atria` library

Every global, struct, enum and window type a config imports, one page each, written from the doc comments of the library's `.slint` files. The framework's names (`LayerWindow`, `Shell`, `Lists`, …) come from `@atria/lib.slint`; a service's come from its own file, such as `@atria/audio.slint`, so a config parses only the services it names. Grouped by the file that declares them. [Events](events.md) lists the handlers a window may declare. A global's page names the examples that import it, as paths in the repository's `examples/`; the package has them in `share/atria/examples`.

## appearance.slint

- [`AppearanceColorScheme`](AppearanceColorScheme.md): The desktop's colour scheme, as the user chose it in the system's settings.
- [`Appearance`](Appearance.md): The system's appearance settings, from the freedesktop settings portal.

## applications.slint

- [`ApplicationAction`](ApplicationAction.md): An extra thing an application offers.
- [`ApplicationEntry`](ApplicationEntry.md): An installed application, from its desktop entry.
- [`Applications`](Applications.md): The installed desktop applications, which can be searched and launched.

## attempt.slint

- [`AttemptStatus`](AttemptStatus.md): Where an attempt is.

## audio.slint

- [`AudioDirection`](AudioDirection.md): Whether a node plays or records.
- [`AudioDeviceKind`](AudioDeviceKind.md): What a sink or source is, from its form factor and icon.
- [`AudioBus`](AudioBus.md): How a sink or source is connected, from `device.bus`.
- [`AudioPort`](AudioPort.md): One of a sink's or source's ports, such as headphones or speakers: a route of its sound card that can serve it.
- [`AudioDevice`](AudioDevice.md): A sink or source.
- [`AudioStream`](AudioStream.md): An application playing or recording.
- [`AudioProfile`](AudioProfile.md): A profile of a card, as PipeWire lists it.
- [`AudioCard`](AudioCard.md): A sound card (a PipeWire device of media class `Audio/Device`) and its profiles.
- [`Audio`](Audio.md): The devices to choose from, the applications playing and recording, and the defaults, from the audio service on PipeWire.

## availability.slint

- [`ServiceAvailability`](ServiceAvailability.md): What a global's `availability` says: `available`, or the reason the service doesn't reach its backend.

## backlight.slint

- [`BacklightDevice`](BacklightDevice.md): One backlight device: a screen's or a keyboard's.
- [`Backlight`](Backlight.md): The screen's and the keyboard's backlights, from the backlight service.

## bluetooth.slint

- [`BluetoothAdapter`](BluetoothAdapter.md): A Bluetooth adapter: the computer's own radio.
- [`BluetoothDeviceKind`](BluetoothDeviceKind.md): What kind of device a device is, for its icon.
- [`BluetoothDevice`](BluetoothDevice.md): A device an adapter knows: paired with it, or found while discovering.
- [`BluetoothRfkill`](BluetoothRfkill.md): Whether the Bluetooth radios are blocked, over all of them.
- [`BluetoothRequestKind`](BluetoothRequestKind.md): What pairing asks, and how to answer.
- [`BluetoothRequest`](BluetoothRequest.md): A question pairing asks the user.
- [`BluetoothFailureReason`](BluetoothFailureReason.md): Why a call of the bluetooth service failed: BlueZ's error names grouped into what a person can act on, after the reasons every service shares.
- [`BluetoothFailure`](BluetoothFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`BluetoothAttempt`](BluetoothAttempt.md): How the latest call of an action on a target went.
- [`Bluetooth`](Bluetooth.md): Bluetooth, from the bluetooth service on BlueZ: adapters, devices, pairing, and whether the radio is blocked.
- [`BluetoothPairingAgent`](BluetoothPairingAgent.md): Makes the shell BlueZ's pairing agent while it exists: pairing's questions, from this shell or from a device that starts a pairing, show in `Bluetooth.request`.
- [`BluetoothDiscovery`](BluetoothDiscovery.md): Discovers devices while it exists: every adapter that's on looks for devices to pair, one that comes or is turned on meanwhile too.

## calculator.slint

- [`CalculatorResult`](CalculatorResult.md): The answer to an expression.
- [`CalculatorFailureReason`](CalculatorFailureReason.md): Why an expression has no value.
- [`CalculatorFailure`](CalculatorFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`CalculatorAttempt`](CalculatorAttempt.md): How the latest call of an action on a target went.
- [`Calculator`](Calculator.md): Scientific calculation with units, by numbat (<https://numbat.dev>): `3 ft to cm`, `sin(30°)`, `5 km / 20 min -> km/h`.

## capture.slint

- [`CaptureWindow`](CaptureWindow.md): A window a capture can target.
- [`CaptureKind`](CaptureKind.md): What a capture is of.
- [`CaptureTarget`](CaptureTarget.md): An output or a window.
- [`CaptureRegion`](CaptureRegion.md): A rectangle of pixels in the still, from its top left corner; the still's pixels, not logical ones: at scale 2, twice the output's logical size.
- [`CaptureFailureReason`](CaptureFailureReason.md): Why `Capture.capture-attempt`, `save-attempt` or `copy-attempt` has failed.
- [`CaptureFailure`](CaptureFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`CaptureAttempt`](CaptureAttempt.md): How the latest call of an action on a target went.
- [`Capture`](Capture.md): Pictures of the screen from the compositor's capture protocols, on any compositor that has `ext-image-copy-capture-v1` (outputs also through `wlr-screencopy`), from the protocols service.

## clipboard.slint

- [`ClipboardKind`](ClipboardKind.md): What a selection is, by the formats it offers.
- [`ClipboardSelection`](ClipboardSelection.md): The current selection.
- [`ClipboardEntry`](ClipboardEntry.md): One entry of the history.
- [`Clipboard`](Clipboard.md): The clipboard's selection, and a history of what was copied, on any compositor with `ext-data-control-v1` or `wlr-data-control`, from the protocols service.
- [`ClipboardHistory`](ClipboardHistory.md): Keeps the history of what is copied, from every selection, while it exists, also while every bar is hidden: a copy made then would otherwise be lost.

## clock.slint

- [`ClockParts`](ClockParts.md): A time broken into calendar fields, in the local time zone.
- [`ClockDay`](ClockDay.md): A day of a month view, in the local time zone.
- [`Clock`](Clock.md): The time now, and functions to write and compute dates in the local time zone.

## compositor.slint

- [`CompositorWindow`](CompositorWindow.md): A window.
- [`CompositorWorkspace`](CompositorWorkspace.md): A workspace.
- [`CompositorKeyboardLayout`](CompositorKeyboardLayout.md): A keyboard layout.
- [`Compositor`](Compositor.md): The windows on workspaces, on whichever compositor the session runs.

## exec.slint

- [`ExecResult`](ExecResult.md): How a command that `run` started ended and what it wrote.
- [`ExecFailureReason`](ExecFailureReason.md): Why a command didn't run: what `Exec.run-attempt` says when it has failed.
- [`ExecFailure`](ExecFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`ExecAttempt`](ExecAttempt.md): How the latest call of an action on a target went.
- [`Exec`](Exec.md): Runs commands and programs in the background.

## gamma.slint

- [`GammaOutput`](GammaOutput.md): One output and the tint it has.
- [`Gamma`](Gamma.md): The colour temperature and brightness of the outputs (night light), on any compositor with `wlr-gamma-control`, from the protocols service.
- [`GammaLease`](GammaLease.md): Tints every output without a tint of its own while it exists.

## greetd.slint

- [`GreetdPhase`](GreetdPhase.md): Where the login stands.
- [`GreetdUser`](GreetdUser.md): A user to log in as.
- [`GreetdSession`](GreetdSession.md): A Wayland session to start.
- [`GreetdFailureReason`](GreetdFailureReason.md): Why the conversation failed: what `Greetd.login-attempt` says when it has failed.
- [`GreetdFailure`](GreetdFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`GreetdAttempt`](GreetdAttempt.md): How the latest call of an action on a target went.
- [`Greetd`](Greetd.md): Logging in through greetd, for a greeter config: the users and sessions to choose from, and the login as PAM asks its questions.

## hyprland.slint

- [`HyprlandLanguage`](HyprlandLanguage.md): The language the running Hyprland takes its dispatchers in: Lua from 0.57 (and 0.55, 0.56 with a Lua config), hyprlang before.
- [`HyprlandWindow`](HyprlandWindow.md): A window of a special workspace.
- [`HyprlandSpecialWorkspace`](HyprlandSpecialWorkspace.md): A special workspace: windows Hyprland shows over a monitor's workspace on request, such as a scratchpad.
- [`Hyprland`](Hyprland.md): What only Hyprland has: dispatchers, the submap, special workspaces.

## icons.slint

- [`Icons`](Icons.md): Icons by name, as images.

## idle.slint

- [`IdleInhibitorSource`](IdleInhibitorSource.md): Where an inhibitor comes from.
- [`IdleInhibitor`](IdleInhibitor.md): Something that keeps the session from idling.
- [`Idle`](Idle.md): Whether the user has been idle, and what keeps the session from going idle: the compositor's idle notifications and the programs that inhibit through `org.freedesktop.ScreenSaver` or a logind lock.
- [`IdleInhibitorServer`](IdleInhibitorServer.md): Serves `org.freedesktop.ScreenSaver` while it exists, so that browsers and players that call `Inhibit` keep the session from idling.

## images.slint

- [`Images`](Images.md): Pictures from files, scaled to the size a config asks for.

## input.slint

- [`ClickArea`](ClickArea.md): A TouchArea that reports clicks with any button, presses, releases, a press that lasts, and wheel steps.
- [`SliderArea`](SliderArea.md): Turns presses, drags, the wheel and accessible increments into a value from 0 to `maximum` (1 by default), without drawing anything and without assigning its own `value`, so `value` can stay bound to a service.
- [`AreaPicker`](AreaPicker.md): A region picked with the pointer, and nothing drawn: the element is a TouchArea the size of its parent, the window, and a config draws the dim, the border and the handles from `area-*`.
- [`SecretField`](SecretField.md): A text field for a secret that doesn't stay: a password, a passphrase, a PIN.
- [`ListCursor`](ListCursor.md): A keyboard cursor over a list or a grid: the arithmetic, the empty list, wrap, columns.
- [`HoverGroup`](HoverGroup.md): Keeps the state and the timer of panels that open when the pointer rests on their trigger and close when it leaves, with delays.

## inputmethod.slint

- [`InputMethodPurpose`](InputMethodPurpose.md): What a text field says it wants to be filled with (`zwp_text_input_v3`'s content purpose).
- [`InputMethod`](InputMethod.md): The text field of another client that has the keyboard and wants text, on a compositor with `zwp_input_method_v2` and `zwp_virtual_keyboard_v1`, from the protocols service.
- [`InputMethodKeyboard`](InputMethodKeyboard.md): Watches the text fields of other clients: place it in the keyboard's window, which must be a `Logic`, since the keyboard has to learn that a field went active before it shows.

## launchsearch.slint

- [`LaunchSearchItem`](LaunchSearchItem.md): A row of a launcher: an installed application, or an item of the config's own.
- [`LaunchSearch`](LaunchSearch.md): The applications and the config's own items, ranked for a text.

## lists.slint

- [`ListCompare`](ListCompare.md): How a condition compares a row's field with its value.
- [`ListAggregate`](ListAggregate.md): What `Lists.aggregate-…` computes over a number field.
- [`ListCondition`](ListCondition.md): A test of a row: its field `field` (a field's name in `kebab-case`) compared with `value`.
- [`Lists`](Lists.md): Counting, filtering, finding and sorting a list of the library's rows, which a binding can't otherwise do.

## lock.slint

- [`LockPhase`](LockPhase.md): Where the lock stands.
- [`LockMethodState`](LockMethodState.md): Where one passive authentication method stands.
- [`LockMethod`](LockMethod.md): One passive authentication method, such as a fingerprint reader.
- [`LockFailureReason`](LockFailureReason.md): Why a lock or an answer failed: what `Lock.lock-attempt` and `Lock.answer-attempt` say when they have failed.
- [`LockFailure`](LockFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`LockAttempt`](LockAttempt.md): How the latest call of an action on a target went.
- [`Lock`](Lock.md): Locking the session and unlocking it through the authentication methods the administrator set up, for a config with a `LockWindow`.

## media.slint

- [`MediaPlaybackStatus`](MediaPlaybackStatus.md): Whether a player plays.
- [`MediaLoopStatus`](MediaLoopStatus.md): How a player repeats.
- [`MediaCapabilities`](MediaCapabilities.md): What a player lets the user do; a player that says nothing allows nothing.
- [`MediaTrack`](MediaTrack.md): The track a player is on.
- [`MediaPlayer`](MediaPlayer.md): A media player, such as a music player or a browser tab playing a video.
- [`Media`](Media.md): Media players, from the media service on MPRIS: every player on the session bus, its track, and its controls.

## network.slint

- [`NetworkGlobalState`](NetworkGlobalState.md): How connected the computer is, over all its devices.
- [`NetworkConnectivity`](NetworkConnectivity.md): Whether the internet is reachable, as NetworkManager's check last found.
- [`NetworkConnectionKind`](NetworkConnectionKind.md): What kind of connection a connection is.
- [`NetworkSecurity`](NetworkSecurity.md): What it takes to join a Wi-Fi network.
- [`NetworkBand`](NetworkBand.md): A Wi-Fi frequency band.
- [`NetworkAccessPoint`](NetworkAccessPoint.md): A Wi-Fi network as one Wi-Fi device sees it: the strongest access point of its name, or the one the device is connected to.
- [`NetworkPrimary`](NetworkPrimary.md): The connection the internet is reached through: the one a bar shows.
- [`NetworkDeviceKind`](NetworkDeviceKind.md): What kind of network device a device is.
- [`NetworkDeviceState`](NetworkDeviceState.md): How far a device is connected.
- [`NetworkAddress`](NetworkAddress.md): An IP address with its prefix length, such as `192.168.1.20` and 24.
- [`NetworkConnectionRef`](NetworkConnectionRef.md): A connection, by UUID and name.
- [`NetworkDevice`](NetworkDevice.md): A network device, such as a Wi-Fi card or an Ethernet port.
- [`NetworkActiveState`](NetworkActiveState.md): How far an active connection is up.
- [`NetworkActiveConnection`](NetworkActiveConnection.md): A connection that is up, or on its way up or down.
- [`NetworkSavedConnection`](NetworkSavedConnection.md): A saved connection: what `Network.set-active` can start.
- [`NetworkSecretReason`](NetworkSecretReason.md): Why NetworkManager asks for a secret.
- [`NetworkSecretField`](NetworkSecretField.md): One value a request for secrets asks the user for.
- [`NetworkSecretRequest`](NetworkSecretRequest.md): NetworkManager can't complete a connection without secrets and asks the user for them.
- [`NetworkTraffic`](NetworkTraffic.md): The traffic through one device over the last second.
- [`NetworkFailureReason`](NetworkFailureReason.md): Why a call of the network service failed, or a device's attempt to connect did.
- [`NetworkFailure`](NetworkFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`NetworkAttempt`](NetworkAttempt.md): How the latest call of an action on a target went.
- [`Network`](Network.md): The network, from the network service on NetworkManager: devices, connections, Wi-Fi networks, and traffic rates (`traffic(device-id)`).
- [`NetworkSecretAgent`](NetworkSecretAgent.md): Makes the shell NetworkManager's secret agent while it exists: a connection that needs a secret NetworkManager doesn't hold shows in `Network.secret-request`.

## niri.slint

- [`Niri`](Niri.md): What only niri has: the overview and raw actions.

## notifications.slint

- [`NotificationAction`](NotificationAction.md): A button of a notification: invoking it tells the application `id`.
- [`NotificationUrgency`](NotificationUrgency.md): How much a notification asks for attention (`urgency` hint): a critical one neither expires nor waits for do-not-disturb to end.
- [`Notification`](Notification.md): A notification as the shell shows it.
- [`Notifications`](Notifications.md): The desktop's notifications, from the notifications service: the notification server on the session bus, with its history and do-not-disturb.
- [`NotificationServer`](NotificationServer.md): Makes the shell the desktop's notification server while it exists: it owns `org.freedesktop.Notifications` and answers the applications' calls, also while every bar is hidden.
- [`NotificationHold`](NotificationHold.md): Holds the banners while it exists: no banner expires, and when the last one goes each banner gets the time it had left, at least two seconds.
- [`NotificationLinger`](NotificationLinger.md): Keeps a banner that has left (expired, dismissed, closed by its application, seen) in `banners` with `leaving` set for `duration`, so the banner can fade out; without one it goes at once.

## outputs.slint

- [`OutputMode`](OutputMode.md): One mode of an output.
- [`OutputTransform`](OutputTransform.md): How an output is rotated and flipped, as `wl_output.transform`.
- [`Output`](Output.md): One output, switched on or not.
- [`OutputStatus`](OutputStatus.md): Whether changes to the outputs are in effect and wait to be confirmed, or were taken back.
- [`OutputFailureReason`](OutputFailureReason.md): Why `Outputs.test-attempt` or `Outputs.apply-attempt` has failed.
- [`OutputFailure`](OutputFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`OutputAttempt`](OutputAttempt.md): How the latest call of an action on a target went.
- [`Outputs`](Outputs.md): The outputs (monitors) the compositor has and how they are set up, on any compositor with `wlr-output-management`, from the protocols service.

## pad.slint

- [`PadLayout`](PadLayout.md): Whose labels a controller's buttons carry.
- [`PadController`](PadController.md): A connected game controller.
- [`PadDesktop`](PadDesktop.md): Desktop mode's state.
- [`PadFailureReason`](PadFailureReason.md): Why desktop mode failed.
- [`PadFailure`](PadFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`PadKey`](PadKey.md): A key for the shell, from the D-pad (repeated while held: after 350 ms, then every 80 ms), cross, circle, L1, and R1.
- [`PadButton`](PadButton.md): A button named by its position on a `PlayStation` controller; the guide, start, select, and stick buttons have the same name on every controller.
- [`Pad`](Pad.md): Game controllers: which are connected, the shell's wheel, and desktop mode's virtual pointer and keyboard.
- [`PadPointer`](PadPointer.md): Desktop mode while it exists: a virtual pointer and keyboard the controllers drive.
- [`PadKeysToShell`](PadKeysToShell.md): Sends the D-pad, cross, and circle to the shell as `pad-key-pressed` while it exists, instead of to the focused application as arrow keys, Enter, and Escape.
- [`PadGrab`](PadGrab.md): Takes the controllers exclusively while it exists, so that a game reading the controller's input device doesn't get the same presses the shell reacts to.

## pam.slint

- [`PamNotice`](PamNotice.md): Something a PAM module said that needs no answer.

## pinentry.slint

- [`PinentryMode`](PinentryMode.md): What the request asks of the user.
- [`PinentryRequest`](PinentryRequest.md): A question gpg-agent asks the user.
- [`PinentryFailureReason`](PinentryFailureReason.md): Why an answer failed: what `Pinentry.answer-attempt` says when it has failed.
- [`PinentryFailure`](PinentryFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`PinentryAttempt`](PinentryAttempt.md): How the latest call of an action on a target went.
- [`Pinentry`](Pinentry.md): GnuPG's pinentry: gpg-agent asks for a passphrase, a PIN or a confirmation, and the user answers in the config's dialog instead of a window of another program.
- [`PinentryAgent`](PinentryAgent.md): Makes the shell listen for gpg-agent's pinentry program while it exists: requests show in `Pinentry.request`, answered by `answer`, `confirm`, `check-quality`, `stop-timeout` and `cancel`.

## polkit.slint

- [`PolkitPhase`](PolkitPhase.md): Where the request being answered stands.
- [`PolkitDetail`](PolkitDetail.md): A fact about the request that polkit or the requesting program gave.
- [`PolkitIdentity`](PolkitIdentity.md): A user who may authenticate the request.
- [`PolkitRequest`](PolkitRequest.md): A request polkit asks the user to authorize.
- [`PolkitFailureReason`](PolkitFailureReason.md): Why an answer failed: what `Polkit.answer-attempt` says when it has failed.
- [`PolkitFailure`](PolkitFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`PolkitAttempt`](PolkitAttempt.md): How the latest call of an action on a target went.
- [`Polkit`](Polkit.md): The session's authentication agent: polkit asks to authorize an action, and the user answers PAM's questions in the config's dialog.
- [`PolkitAgent`](PolkitAgent.md): Makes the shell the session's authentication agent while it exists: polkit's requests show in `Polkit.request`, answered by `answer`, `select-identity` and `cancel`.

## power.slint

- [`PowerChargeState`](PowerChargeState.md): Whether a battery charges.
- [`PowerWarningLevel`](PowerWarningLevel.md): How low a battery is, by UPower's thresholds: what to warn about.
- [`PowerCharge`](PowerCharge.md): A battery's charge, or the summary of the computer's batteries.
- [`PowerDeviceKind`](PowerDeviceKind.md): What kind of device a battery is in.
- [`PowerDevice`](PowerDevice.md): A device with a battery: the computer's own, a UPS, or a peripheral such as a mouse.
- [`Power`](Power.md): Batteries and the power profile, from the power service on UPower and power-profiles-daemon (or a daemon with its interface, such as tlp-pd).
- [`PowerBatteryAlert`](PowerBatteryAlert.md): Warns about a low battery while it exists: the `power-battery-low` handlers of the windows are called for these levels, also while every bar is hidden.

## privacy.slint

- [`PrivacyKind`](PrivacyKind.md): The kind of source an application captures from.
- [`PrivacyUse`](PrivacyUse.md): An application using a microphone, a camera or a screen capture.
- [`Privacy`](Privacy.md): The applications capturing a microphone, a camera or a screen right now, from the audio service on PipeWire.

## session.slint

- [`SessionActionKind`](SessionActionKind.md): A power action of the machine.
- [`SessionPermission`](SessionPermission.md): Whether the machine lets the user take an action.
- [`SessionInhibitor`](SessionInhibitor.md): A program that holds a block lock on an action, as the confirm step of a power menu names it.
- [`SessionAction`](SessionAction.md): An action and whether the machine lets the user take it.
- [`Session`](Session.md): The machine's power actions.

## shapes.slint

- [`Shapes`](Shapes.md): Functions that answer the `commands` of a `Path`, for gauges, rings and graphs whose stroke, fill and animation the config keeps.

## sketch.slint

- [`SketchTool`](SketchTool.md): What the pointer does on the canvas.
- [`SketchFills`](SketchFills.md): Whether each shape tool fills its shapes.
- [`SketchCanvas`](SketchCanvas.md): One of the two documents.
- [`SketchBrushKind`](SketchBrushKind.md): What the config draws at the pointer in place of the system cursor.
- [`SketchBrush`](SketchBrush.md): What the config draws at the pointer while the tool hides the system cursor.
- [`SketchPoint`](SketchPoint.md): A point in the layout's coordinates.
- [`SketchSelection`](SketchSelection.md): What to draw of the selection, in the layout's coordinates.
- [`SketchRect`](SketchRect.md): A rectangle in the layout's coordinates.
- [`SketchTile`](SketchTile.md): One tile of the drawing, in the asking output's logical pixels.
- [`SketchProperty`](SketchProperty.md): A property of what is drawn that a scroll or a key changes.
- [`Sketch`](Sketch.md): Annotations drawn over the desktop or on a board.

## sources.slint

- [`Source`](Source.md): Something to read a value from.
- [`SourceOutput`](SourceOutput.md): What a source printed: the answer to `Sources.output`.
- [`Sources`](Sources.md): Values from commands and files, for what no service covers (a custom bar module).

## strings.slint

- [`Strings`](Strings.md): Text and number functions for bindings, which Slint's expressions lack.

## sway.slint

- [`SwayScratchpad`](SwayScratchpad.md): A window's relation to the scratchpad.
- [`SwayWindow`](SwayWindow.md): A window of the scratchpad.
- [`Sway`](Sway.md): What only sway has: the scratchpad, the binding mode, raw commands.

## system.slint

- [`SystemCpu`](SystemCpu.md): CPU usage over the last interval, as fractions of the time, 0 idle to 1 busy.
- [`SystemMemory`](SystemMemory.md): Memory and swap, in bytes.
- [`SystemLoad`](SystemLoad.md): How many tasks are running or waiting to run, averaged over 1, 5, and 15 minutes.
- [`SystemProcess`](SystemProcess.md): A process.
- [`SystemSignal`](SystemSignal.md): What a signal does to a process.
- [`SystemSensor`](SystemSensor.md): A sensor, as one selector of `System.sensors` matched it.
- [`SystemDisk`](SystemDisk.md): A filesystem's size in bytes, as `System.disk` answers it.
- [`SystemFailureReason`](SystemFailureReason.md): Why a signal wasn't sent: what `System.signal-attempt` says when it has failed.
- [`SystemFailure`](SystemFailure.md): Why a call failed: the reason to decide on, and a line for a person.
- [`SystemAttempt`](SystemAttempt.md): How the latest call of an action on a target went.
- [`System`](System.md): CPU, memory, uptime, load, temperature sensors, disk usage, and the busiest processes, from the system service, which reads `/proc`, `/sys` and `statvfs`.

## tray.slint

- [`TrayCategory`](TrayCategory.md): What kind of item it is.
- [`TrayStatus`](TrayStatus.md): Whether and how urgently an item wants to be seen.
- [`TrayIcon`](TrayIcon.md): An icon as the application gives it, of an item or of a menu entry.
- [`TrayItem`](TrayItem.md): A tray item.
- [`TrayMenuEntryKind`](TrayMenuEntryKind.md): What a menu entry is.
- [`TrayToggle`](TrayToggle.md): Whether a menu entry is a check box or a radio button.
- [`TrayToggleState`](TrayToggleState.md): A check box's or a radio button's state.
- [`TrayMenuEntry`](TrayMenuEntry.md): An entry of a menu.
- [`TrayMenu`](TrayMenu.md): The answer to `Tray.menu`: the entries of an item's menu.
- [`Tray`](Tray.md): The system tray, from the tray service: the session's status notifier items (KDE's specification, and libappindicator's items such as nm-applet's) and their menus.
- [`TrayWatcher`](TrayWatcher.md): Makes the shell the session's tray host while it exists: it owns `org.kde.StatusNotifierWatcher` (or registers with the watcher that does) and follows the items, also while every bar is hidden.

## user.slint

- [`UserDirs`](UserDirs.md): The user's well-known directories, as absolute paths.
- [`User`](User.md): Who runs the shell: the login and the name to show, the picture, and the well-known folders.

## window.slint

- [`Layer`](Layer.md): The layer-shell layer a window lives on.
- [`Anchors`](Anchors.md): The output edges a window is anchored to.
- [`Margins`](Margins.md): A window's distance from the output edges it's anchored to.
- [`ExclusiveZone`](ExclusiveZone.md): The space a window keeps other windows out of.
- [`PointerInput`](PointerInput.md): Which parts of a window take pointer input: all of it (the default), none (clicks reach what's under it), or the window's `InputRegion` elements only.
- [`PointerScrollSource`](PointerScrollSource.md): What a scroll gesture was made with, as the compositor says.
- [`KeyboardFocus`](KeyboardFocus.md): Which keyboard input a window takes: `none` (the default), all of it while shown (`exclusive`, as a switcher needs), or when the user clicks it or the compositor focuses it (`on-click`).
- [`Decorations`](Decorations.md): Who draws a `NormalWindow`'s title bar and border: the config (`client`, the default) or the compositor (`server`).
- [`CloseResponse`](CloseResponse.md): What a `NormalWindow` does when the compositor asks it to close (the title bar's button, `swaymsg kill`, a key binding), as its `close-requested` callback answers: `hide` (the default) or `keep` it shown.
- [`Shell`](Shell.md): Shows and hides the windows that start hidden (`LayerWindow.starts-hidden`), by their namespace.
- [`Ipc`](Ipc.md): Answers an IPC call later.
- [`Screen`](Screen.md): The output the window is on, set by the runtime: for a `per-output` window, its own output; for any other, the output its surface was last entered on (`wl_surface.enter`), which it keeps until it enters another or the window is hidden.
- [`Pointer`](Pointer.md): The scroll event being dispatched, set by the runtime in each window just before a `scroll-event` handler runs: read it inside the handler.
- [`Surface`](Surface.md): The lifecycle of the window owning this copy of the globals, set by the runtime: whether it is on screen, and whether it is asked to be, for enter and exit animations.
- [`KeyNavigation`](KeyNavigation.md): The keyboard cursor of the window owning this copy of the globals, set by the runtime for a window with `LayerWindow.key-navigation`; the properties stay empty (and `visible` false) for any other window.
- [`Appear`](Appear.md): Turns `appeared` true after the first frame that drew it, so a new element fades in without a `Timer`: `opacity: appear.appeared ? 1 : 0; animate opacity { duration: 200ms; }` next to `appear := Appear { }`.
- [`Marquee`](Marquee.md): Moves its children back and forth inside its own width while they are wider than it, and holds them still while they fit.
- [`Armed`](Armed.md): Says when a consent window may act: `armed` is false while the window is hidden and for `delay` after its first frame is on screen, then true.
- [`InputRegion`](InputRegion.md): A rectangle of the window that takes pointer input when the window has `pointer-input: PointerInput.regions`; it draws nothing and does nothing otherwise.
- [`BlurArea`](BlurArea.md): A rectangle behind which the compositor blurs the window's background, in its shape: wherever the element is, however it moves and whatever clips it, with its `border-radius` and the per-corner radii.
- [`Keyboard`](Keyboard.md): The keyboard's state, the same in every window, set by the runtime, and the keys a config sends to its own windows, for navigation without a keyboard: a controller's D-pad, a wheel, a touch button.
- [`LayerWindow`](LayerWindow.md): A window of the shell: a layer surface the runtime shows.
- [`Logic`](Logic.md): Logic that belongs to no window: watchers that react to a service (`changed` handlers), IPC handlers (`callback` declarations that `atria msg call` reaches), timers, idle steps.
- [`LockWindow`](LockWindow.md): A window of the shell shown while the session is locked: the output's lock surface, which the compositor sizes to the whole output.
- [`NormalWindow`](NormalWindow.md): A window of the compositor's, an ordinary application window: the compositor places it, gives it the keyboard and draws its frame if it does.
- [`DragContent`](DragContent.md): What a drag carries that a program can take: a text, the absolute paths of files, or both.
- [`DragData`](DragData.md): What a `data-transfer` carries, for the drops a `DropArea` takes and the drags a `DragArea` offers.

## Elements for a `Logic` window

These elements must work while no layer window is shown, so a config places them in a `Logic` window.

- [`BluetoothPairingAgent`](BluetoothPairingAgent.md)
- [`IdleInhibitorServer`](IdleInhibitorServer.md)
- [`NetworkSecretAgent`](NetworkSecretAgent.md)
- [`NotificationServer`](NotificationServer.md)
- [`PadPointer`](PadPointer.md)
- [`PinentryAgent`](PinentryAgent.md)
- [`PolkitAgent`](PolkitAgent.md)
- [`PowerBatteryAlert`](PowerBatteryAlert.md)
- [`TrayWatcher`](TrayWatcher.md)
- [`ClipboardHistory`](ClipboardHistory.md)
- [`GammaLease`](GammaLease.md)
- [`InputMethodKeyboard`](InputMethodKeyboard.md)
