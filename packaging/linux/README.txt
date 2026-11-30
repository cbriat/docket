Docket for Linux (beta)
=======================

Docket manages your papers and reviews on PaperPlaza (css.paperplaza.net,
ifac-sms.org, controls.papercept.net). On Linux it runs in your web browser.

Start
-----
    tar xzf Docket-<version>-Linux-x64.tar.gz
    ./docket/docket

Docket opens in your default browser. Keep the terminal open while you work:
Ctrl+C (or closing the terminal) quits Docket. Run `./docket/docket --help`
for the other commands.

The program is for 64-bit Intel/AMD PCs (x86-64) with glibc 2.35 or later
(Ubuntu 22.04, Debian 12, Fedora 36 or newer). On other machines, build it
from source (see below).

What is different from the Mac version
--------------------------------------
- Docket runs in your browser, not in its own windows; no tray icon.
- Automatic invitations and PaperPlaza notes run only while Docket runs.
- "Open at login" and notifications are not available yet.
- The calendar shows the review and decision deadlines, not your own events.

Where things are kept
---------------------
- Settings, templates and automatic invitations: ~/.config/docket
- Saved passwords: the system keyring (GNOME Keyring, KWallet), entries
  for the service "Docket". Without a keyring, Docket logs in but cannot
  save the password, and says so.
- Downloaded PDFs are copied to ~/Downloads when you ask.
Docket talks only to the PaperPlaza site you log in to.

Build from source
-----------------
Needs Rust (https://rustup.rs) and a C compiler (build-essential, gcc):
    git clone https://github.com/cbriat/docket.git && cd docket
    cargo build --release
    ./target/release/docket

Remove Docket
-------------
Delete the docket folder and ~/.config/docket, and remove the "Docket"
entries from your keyring (for example with Seahorse, "Passwords and Keys").

Problems
--------
This is a beta. If something does not work or looks wrong, note what you did
and what you saw and send it to the person who gave you Docket. Please do
not send screenshots that show confidential reviews.
