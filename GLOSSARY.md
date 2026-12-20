# LAN Control

A local network system for controlling computers and sharing files through phone and desktop browsers without a cloud service.

## Language

### Pairing & Trust

**Host**:
The desktop computer running the background control service and receiving input or system actions over the local network.
_Avoid_: Server, agent, daemon, target PC

**Remote**:
The phone or desktop browser used to control a **Host** or exchange files and text with devices connected to it.
_Avoid_: Client, controller, handset, mobile app

**Pairing Ticket**:
A short-lived, single-use credential presented by a **Host** (typically via QR code) that authorizes a **Remote** to establish trust.
_Avoid_: Invite link, OTP, QR token, room code

**Trusted Device**:
A paired **Remote** recognized by the **Host** across reconnects until explicitly revoked by the desktop user. A new scan can renew the same identity only with proof of the previous pairing key.
_Avoid_: Peer, paired client, authorized device

**Pairing Access**
The permission the **Host** assigns to a **Pairing Ticket**. Control access includes input and screen viewing. Transfer-only access allows file and text exchange. Changing a ticket leaves existing authorizations intact.

**Computer Shortcut**
A public **Host** origin and an optional local nickname. Opening a shortcut reconnects using the destination's own pairing record. Each **Host** has an independent set of devices and files.

**Pairing Key**
A persistent 256-bit credential established by QR-bound X25519 and HKDF-SHA256. A **Trusted Device** and the **Host** use it to authenticate a fresh Noise handshake on each connection and to prove identity during renewal.

**Session Keys**
Temporary keys derived after a Noise NNpsk0 handshake with fresh X25519 keys on both endpoints. HTTP exchanges and WebSocket frames use separate keys. Only the **Remote** and the **Host** share them. The Host decrypts transfers before forwarding them.

**Connection Mode**
The **Host** serves the **Remote** over HTTP on a trusted LAN by default. Switching to HTTPS adds browser authentication of the page, TLS and WSS. Each mode has its own **Trusted Device** authorizations. The **Host Console** remains on loopback HTTP.

**Control Session**
One authenticated live connection between a **Trusted Device** and the **Host**. Closing it invalidates the associated HTTP transfers and session keys. Reconnecting performs a fresh handshake automatically.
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
A 9-byte binary sample carrying relative cursor movement, scrolling, or normalized absolute cursor position from a **Remote** to the **Host**. Absolute movement requires an active screen subscription and uses the same two signed big-endian fields with values from 0 to 32767.
_Avoid_: Mouse packet, touch sample, raw event

**Screen Frame**:
A binary display snapshot pushed from the **Host** to subscribed **Remote** sessions carrying compressed desktop pixels and display geometry metadata.
_Avoid_: Video chunk, screenshot packet, mirror buffer

**Peer Drop**:
A file, camera photo or text snippet sent through the **Host** to a specific **Trusted Device** or to all devices. The Host stores files in plaintext. A shared file remains available to all paired devices, including future ones. Text notifications reach online recipients only.
_Avoid_: Chat message, P2P packet, relay payload

**Deck**:
A customizable grid of **Macro Tile** triggers displayed on a **Remote** for one-tap execution of **Host** shortcuts or system actions.
_Avoid_: Dashboard, macro pad, button panel, stream deck

**Macro Tile**:
A single triggerable button on a **Deck** bound to a **Command** and an optional live state indicator.
_Avoid_: Widget, hotkey button, shortcut card
