# Ship your players one SixM build

[Setup](../../apps/sixm-server/HOSTING.md) · [Updating a server](updates.md) · [Launcher guide](../../apps/sixm-launcher/README.txt)

The Windows launcher normally installs the latest signed SixM release each time a player starts it. A server
operator can name one release instead. Players then need only the launcher: on every start it installs the
release you picked, and it doesn't put the latest release back over it.

## How it works

1. You keep a small text file on your own website. It holds one release tag, such as `test-61`.
2. You put a file named `sixm-pin.json` next to `sixm-launcher.exe` and give your players that folder.
3. On each start (PLAY, INSTALL ONLY, or `launcher.bat` from a command prompt) the launcher:
   - reads the tag from your text file,
   - downloads `SHA256SUMS.txt` and `sixm.dll` from
     `https://github.com/<repo>/releases/download/<tag>/`, and `sixm_host.dll` too when
     `SHA256SUMS.txt` lists it,
   - checks that the SHA-256 of each file is the one `SHA256SUMS.txt` lists,
   - writes each new file beside the old one and then renames it into place, and keeps the old ones as
     `sixm.dll.before-launcher.bak` and `sixm_host.dll.before-launcher.bak`.
4. If the files already match, nothing is downloaded.

The two DLLs are a pair. If anything fails (no network, your text file is down, the release has no
`sixm.dll`, a hash doesn't match, the game started meanwhile), the launcher says why and changes neither
file: the game starts with the `sixm.dll` and `sixm_host.dll` already there. Only when there is no host
at all does the launcher put in its built-in one, so the game can start. It never leaves half a file. It
never installs the latest release while `sixm-pin.json` is there, even when that file can't be read.

To change the build for everyone, change the tag in your text file. To go back to the official release,
delete `sixm-pin.json` (or leave `pin_url` empty).

## The file

`sixm-pin.json`, next to `sixm-launcher.exe`:

```json
{
  "pin_url": "https://example.org/live.txt",
  "repo": "ElPistoleroDev/sixm"
}
```

| Key | What it is |
|---|---|
| `pin_url` | An `https://` address. Its answer is the tag, as plain text: letters, digits, `.`, `_` or `-`, up to 64 characters. Spaces and a line break around it are fine. Anything else is refused. |
| `repo` | Optional. The GitHub `owner/name` whose releases are used. Leave it out for `ElPistoleroDev/sixm`. |

The launcher only downloads from `github.com/<repo>/releases/download/<tag>/`. It never asks the GitHub API, so
GitHub's API limits don't apply. A file with unknown keys, an `http://` address or a malformed `repo` is
refused with a message.

## Ship it to players

1. Download `SixM-Windows-Launcher.zip` from a release and extract it. Test-build releases (`test-<n>`,
   built from `test-build/**` branches) have it too, next to `sixm.dll`, `sixm_host.dll` and
   `SHA256SUMS.txt`. Use a launcher built from source that has this feature: an older launcher ignores
   `sixm-pin.json` and installs the latest official release.
2. Add your `sixm-pin.json` to that folder, next to `sixm-launcher.exe` and `launcher.bat`.
3. Zip the folder again and give it to your players. They extract it and run `launcher.bat`, as the
   [launcher guide](../../apps/sixm-launcher/README.txt) says.

It works for every runner the launcher knows, VODKA included: the DLL goes to the same mods folder the
launcher uses for the official release (with VODKA, its extra mods folder if one is set, else `mods` next
to `vodka.exe`). The host goes where the launcher always puts it.

If the release lists `sixm_host.dll`, that host is installed and the launcher's built-in host is not put
over it. If the release has no host, the launcher installs its built-in host, as it does without a pin.
Test builds from `test-build/**` branches ship their own host, so use those as they are.

## What the check proves, and what it doesn't

The official release is signed. `update.json` holds the build number and the SHA-256 of `sixm.dll`, and
`update.sig` is the SixM release key's signature of it. The launcher checks that signature with the public
key built into it before it installs anything. So nobody without the release key can make it install a
DLL.

A pinned release has no such signature. `SHA256SUMS.txt` comes from the same release as `sixm.dll`, so the
check shows the file arrived whole, not who made it. Whoever can change your text file, or publish a
release in the repository you named, chooses the code your players run. Keep both locked down: a
web host you control for the text file, and a repository where only people you trust can publish
releases.

## Things to keep in mind

- **Use the same build on the server.** A server with `same_build` on (the default) lets in only its own
  build. If your pinned DLL is another build, players are refused. Test builds have SixM's own
  self-update turned off, so they can't change to the server's build by themselves either.
- **Self-update.** A signed release's `sixm.dll` updates itself in the game. If you pin one, it can still
  move to a newer official release during play until the next start. Test builds don't do this.
  See [Updates](../UPDATES.md) for `no-update.txt`.
- **Players can change it.** The file sits on the player's PC. A player who deletes it gets the official
  release again.

[Launcher source](../../apps/sixm-launcher/src/pinned.rs)
