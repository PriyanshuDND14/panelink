# Why the monitor goes away: lock, sleep, login and lid

Findings for step 6, on Fedora 44, GNOME 50.6 and systemd 259.

## Screen lock (confirmed)

GNOME Shell turns remote access off outside the normal session: its
`unlock-dialog` mode has `allowScreencast: false`, and `main.js` then calls
Mutter's `inhibit_remote_access()`. Our screencast session is closed and the
virtual monitor goes with it. An idle screen locks too.

Seen on the test laptop: `session ended: video pipeline: stream error: target not
found`, about 90 seconds before the password was entered.

The daemon then makes it permanent: it tries each plugged-in device once, so the
monitor stays away until the cable is replugged.

Limitation: there is no virtual monitor while the screen is locked. Panelink does
not work around this; the device should say the computer is locked and resume
after unlock.

## Suspend (not yet observed)

## Log out and in (not yet observed)

## Lid (the laptop stays awake)

Seen on the test laptop: with the tablet streaming, the lid was closed for 28
seconds. logind logged no suspend and the session did not end. What the screens
showed, and whether the tablet became primary, is not yet recorded.

Mutter reports `HasExternalMonitor = true` with only the built-in panel and the
virtual monitor, and `gsd-power` holds a `handle-lid-switch` block inhibitor. So
GNOME appears to treat the tablet like an HDMI monitor already. logind here has
`HandleLidSwitch=suspend` and `HandleLidSwitchDocked=ignore`, with `Docked=no`.