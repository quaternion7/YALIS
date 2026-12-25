# Desktop controls

## First connection

1. Open the tray window on each computer. If it shows **Start service**, start
   the installed service. Choose **Host** on the computer with the physical
   keyboard and mouse and **Client** on the destination.
2. Use **Copy details** under **My connection details** on each computer.
   On the other computer, paste that block or enter the name, IP address and
   port, and public certificate manually. Compare the public key before
   selecting **Trust peer and connect**.
3. After connection, open **Devices** to see where input is going. Selecting
   a row opens its settings. **Edit order** on the Host changes the shared
   selector order. Green audio and microphone indicators mean streaming.
   Gray means the direction is enabled and waiting.
4. Open **Settings** for local preferences and **Change role**. Changing
   role disconnects sharing. Returning to a saved role restores its peers.
   **Start with the system** and **Connect automatically** are independent.
   Closing the window keeps the tray running. **Quit** in the header disconnects
   sharing and exits the desktop app, including its tray and audio worker.

For a Linux Host, [select input devices](INSTALL.md#linux-host-inputs) before
connecting. Linux Host, Windows Client and KDE Plasma Wayland support are
experimental. Keep XWayland enabled on Plasma.

## Switching and clipboard

Open **Settings → Switching & clipboard** on the Host or a connected desktop
client. Enter a chord such as `Ctrl+F9` in **Main switch shortcut** and click
**Apply**. The Host saves it and reconnects the previously requested peers.
The client confirms the change from the Host’s reported binding.

Tap the switch shortcut (F12 by default) for the last-used device. Hold it to
show the ordered device selector. Select a numbered device with a number key
or the corresponding function key while holding the shortcut. Configure
edge and corner destinations on the computer you are leaving. Its edge toggle
temporarily disables those rules, including during games.

Ctrl+F12 requests paste from another device. With one eligible source, paste is
direct. With several, choose the source from the picker. On two file-capable desktops, copying a single file or its absolute path opens a
choice on the receiving computer. **Paste path** types the original clipboard text
through the normal paste shortcut. **Save file** opens the system save dialog and
transfers the file to the selected location. Cancelling leaves the destination
untouched. The file transfer limit is 1 GiB. Older peers exchange paths as text. Configure the receiving OS for the layout of the physical keyboard.

## Audio

Select the remote device under
**Devices** and open **Audio**. Enable each direction on
both ends. Audio can keep playing when another computer has input focus.

| On the Host, under each client | On the client, under its Host |
| --- | --- |
| Receive client audio, select the playback device and set this client's volume. | Send this computer's audio and choose the output to capture. |
| Share the Host microphone and choose its input device. | Enable the Host microphone and adjust its received volume. On Linux select **YALIS Host Microphone** in the recording app. |

Windows Clients capture a playback device using WASAPI loopback. Linux Hosts
use PulseAudio or PipeWire's Pulse server. Each role has separate sharing permissions.

Under **Devices → Connection quality**, each measured audio direction has its own line and estimated one-way latency in milliseconds.
Both audio workers sample their queues in five-second windows. The estimate includes
capture, codec delay, half the audio connection RTT and observed time in playout.
Windows contributes endpoint callback timing. Linux includes the requested 20 ms
PulseAudio buffer. External devices, app buffers and asymmetric network delay can
change what you hear or record. Readings require two peers with timing support.

**System Default** follows local device changes. An explicitly selected device
stays pinned. Audio choices are saved per trusted peer. Event sounds have a
separate local mute, volume and sound pack.

## Input and recovery

On X11 and Plasma Wayland the sensitivity slider affects only the YALIS virtual mouse. The Windows
client uses relative input injection and follows Windows pointer settings.
On the Host, select a client in **Devices**. **Connection quality** shows its
network RTT, output latency and microphone latency. Selecting the Host shows
its local input response. On a client, the chart always shows its connection
to the Host and its local input response, which includes input scheduling.
Each peer keeps its own last 60 seconds while the window is open. Switching
rows preserves that history. Gaps mark missing samples or a disconnected peer.
A physical Ctrl+Alt+Del on a Windows Host may open the local security desktop.
After recovery, switch explicitly to send input to another computer again.

## Windows Client microphone

Only this direction needs an existing virtual audio route on Windows.
YALIS keeps the Windows default devices unchanged. Output sharing works
independently.

1. Under **Devices**, select the Host and open **Audio**. If YALIS finds one
   direct virtual cable it preselects it. Sharing stays off until you enable it.
2. If no compatible pair appears, enable both ends in Windows Sound settings
   or get [VB-CABLE from VB-Audio](https://vb-audio.com/Cable/). Follow the
   vendor's setup instructions, restart Windows and click **Refresh audio devices**.
   The driver is optional and installed separately.
3. For **Microphone route**, choose **CABLE Input**. Enable **Use … microphone**
   here and **Share this computer's microphone** on the Host.
4. In the call or recording app, choose **CABLE Output** as the microphone.
   Use the Client's microphone volume slider to adjust the received level.

For VoiceMeeter, select the matching virtual strip explicitly, route it to
the indicated recording bus and disable local monitoring. The mixer determines
what reaches the recording app. Use a dedicated bus to avoid mixing in other
sounds. Keep **Capture output** separate from the microphone route.

If a cable disappears, YALIS waits for the same endpoint. It never substitutes
a speaker. A reinstalled driver can have a new ID, so you may need to select
the cable again. Renamed or unknown pairs may be unavailable.
