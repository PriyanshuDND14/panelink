# Why the monitor goes away: lock, sleep, login and lid

Findings for step 6, on Fedora 44, GNOME 50.6 and systemd 259.

## Screen lock (fixed)

GNOME Shell turns remote access off outside the normal session: its
`unlock-dialog` mode has `allowScreencast: false`, and `main.js` then calls
Mutter's `inhibit_remote_access()`. Our screencast session is closed and the
virtual monitor goes with it. An idle screen locks too.

Seen on the test laptop: `session ended: video pipeline: stream error: target not
found`, about 90 seconds before the password was entered.

The daemon then made it permanent: it tries each plugged-in device once, so the
monitor stayed away until the cable was replugged.

Asking whether the screen is locked does not work: `org.gnome.ScreenSaver`
reports active only once the screen has faded out (after Super+L it emitted no
`ActiveChanged` at all on the test laptop), while screencasts are refused at
once. So when a session fails, the daemon tries `CreateSession`. If Mutter answers
`Session creation inhibited`, it sends the device `Pause`, keeps the USB link,
and asks again every second; then it creates the monitor and input devices on the
same link. Plugging in while locked takes the same path.

Measured on the test laptop: with the tablet connected, the stream was back about
1 second after unlocking (log timestamps, one-second resolution). Plugging in
while locked showed the locked message, and streamed within the same second as
the unlock.

Limitation: there is no virtual monitor while the screen is locked. Panelink does
not work around this; the device says the laptop is locked and resumes after
unlock.

## Suspend (cannot be tested on this laptop)

It has `AllowSuspend=no` in `/etc/systemd/sleep.conf.d/always-on.conf`, so logind
refuses every request ("Requested suspend operation not supported") and the
kernel has counted no suspends. What a suspend does to the USB link is still
unobserved, and nothing is sent to the device before sleep yet.

## Log out and in (works)

Logging out stops the service with the graphical session, and logging in starts
it again. Measured on the test laptop with the tablet left connected: the new
daemon found it as soon as it started and was streaming about 1 second later (log
timestamps), with no warnings or errors. The tablet has no monitor while nobody
is logged in.

## Lid: the picture froze (fixed)

With the tablet streaming, closing the lid did not suspend the laptop, and input
still worked, but the tablet's picture froze and stayed frozen after the lid was
opened. Only a replug brought it back.

Closing the lid makes Mutter switch the built-in panel off. That monitor change
made Mutter renegotiate the PipeWire stream, after which GStreamer's
`pipewiresrc` delivered nothing (on the laptop) or rare bursts (reproduced in a
headless Mutter by switching off its other monitor), with no error. Restarting
the pipeline on the same stream recovers it and keeps the virtual monitor, so
the daemon now does that after 2.5 seconds without a frame; the source's
keepalive otherwise sends one every second.

Without the tablet, closing the lid makes logind ask to suspend (refused here, see
above). With the tablet streaming it never asked, including two minutes with the
lid closed: Mutter reports `HasExternalMonitor = true` for the virtual monitor and
`gsd-power` holds a `handle-lid-switch` block inhibitor. So Panelink needs no
inhibitor of its own on GNOME. If the screen locks with the lid closed, the
monitor goes away and the lid close counts again, as with no tablet. logind here
has `HandleLidSwitch=suspend` and `HandleLidSwitchDocked=ignore`, `Docked=no`.
