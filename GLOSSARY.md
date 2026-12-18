# LAN Control

A zero-cloud local network remote control system where a smartphone browser pairs with and controls a desktop computer over shared Wi-Fi.

## Language

### Pairing & Trust

**Host**:
The desktop computer running the background control service and receiving input or system actions over the local network.
_Avoid_: Server, agent, daemon, target PC

**Remote**:
The mobile browser or installed PWA instance used by a person to control a **Host**.
_Avoid_: Client, controller, handset, mobile app

**Pairing Ticket**:
A short-lived, single-use credential presented by a **Host** (typically via QR code) that authorizes a **Remote** to establish trust.
_Avoid_: Invite link, OTP, QR token, room code

**Trusted Device**:
A paired **Remote** recognized by the **Host** across reconnects until explicitly revoked by the desktop user.
_Avoid_: Peer, paired client, authorized device

**E2EE Session Key**:
A 256-bit shared symmetric master secret derived locally on a **Trusted Device** and the **Host** via QR-bound `X25519` ECDH + `HKDF-SHA256`, never transmitted over the network and used to authenticate and encrypt all **Control Session** frames and file/peer transfers via `ChaCha20-Poly1305`.
_Avoid_: Bearer token, password, API secret

**Control Session**:
An active, authenticated live connection between one **Trusted Device** and the **Host**.
_Avoid_: Socket, channel, room

**Host Console**:
The loopback-only management view on the **Host** for displaying **Pairing Ticket** QR codes, checking OS permissions, and revoking **Trusted Device** access.
_Avoid_: Admin panel, backend dashboard, control center

### Control & Extension Seams

**Capability**:
A self-contained control domain exposed by the **Host** to a **Remote**, such as pointer motion, keyboard entry, media playback, or shortcut triggers.
_Avoid_: Plugin, feature module, handler, service

**Command**:
A discrete, structured control intent sent within a **Control Session** to invoke an action on a **Capability**.
_Avoid_: Packet, request, message, event

**Pointer Frame**:
A compact binary motion sample carrying high-frequency relative cursor movement or scroll deltas from a **Remote** to the **Host**.
_Avoid_: Mouse packet, touch sample, raw event

**Screen Frame**:
A binary display snapshot pushed from the **Host** to subscribed **Remote** sessions carrying compressed desktop pixels and display geometry metadata.
_Avoid_: Video chunk, screenshot packet, mirror buffer

**Peer Drop**:
A real-time transfer of a file, camera photo, or text snippet from one **Trusted Device** to another specific **Trusted Device** (or all online peers) routed through the **Host** over shared Wi-Fi.
_Avoid_: Chat message, P2P packet, relay payload

**Deck**:
A customizable grid of **Macro Tile** triggers displayed on a **Remote** for one-tap execution of **Host** shortcuts or system actions.
_Avoid_: Dashboard, macro pad, button panel, stream deck

**Macro Tile**:
A single triggerable button on a **Deck** bound to a **Command** and an optional live state indicator.
_Avoid_: Widget, hotkey button, shortcut card
