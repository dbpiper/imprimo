IMPRIMO {V} for macOS (Apple Silicon + Intel, macOS 11 or newer)
================================================================

Install
-------
1. Move "Imprimo.app" to the Applications folder (it replaces an older Imprimo 0.8 there).
2. First start: the app isn't notarized by Apple, so macOS blocks it.
   - Click the app → in the message choose "Done".
   - System Settings → Privacy & Security → next to "Imprimo" click
     "Open Anyway" and confirm with your password.
   Or in Terminal (one line):
     xattr -dr com.apple.quarantine "/Applications/Imprimo.app"
3. From then on it starts normally (Dock, Launchpad).

Open PDFs with the Open button, the File menu or by dropping them on the window.

If it doesn't start, run this in Terminal and send the output:
  "/Applications/Imprimo.app/Contents/MacOS/imprimo"

License
-------
Imprimo is free software under the GNU GPL v3.0 or later (LICENSE.txt).
Bundled libraries and their licenses: THIRD-PARTY-NOTICES.txt.
