# Clippy

Clippy keeps a searchable clipboard history on your Mac. Copy a link, a screenshot, and a few lines of text, then bring back any of them without switching to the original app.

Press **Shift + Command + C**, type part of what you copied, and press **Return**. The selected item is back on your clipboard. Paste it wherever you need it with **Command + V**.

## Run Clippy from source

Clippy runs on macOS 14 Sonoma or later.

1. Clone this repository and open `Clippy.xcodeproj` in Xcode.
2. Select the **Clippy** scheme and **My Mac** as the destination.
3. Press **Command + R**. Clippy appears in the menu bar.

## Find and reuse a clip

Open Clippy with the keyboard shortcut or click its menu bar icon. Use the arrow keys to move through results. If several entries start with the same text, press **Control + Space** to preview the highlighted one.

| Action | Default shortcut |
| --- | --- |
| Copy the selected item | Return |
| Paste directly into the active app | Option + Return |
| Paste as plain text | Option + Shift + Return |
| Pin or unpin an item | Option + P |
| Delete the selected item | Option + Delete |
| Clear history and keep pins | Option + Command + Delete |
| Clear everything, including pins | Option + Shift + Command + Delete |
| Open preferences | Command + Comma |

Pin a snippet you use often, such as a project link or a reply. It stays in your history when you clear unpinned items. To pick an entry without moving the selection, use the shortcut shown beside it.

In **Preferences → General**, you can change the opening shortcut, choose a search mode, or turn on **Paste automatically**. The modifier keys for copying and pasting change with your preferences.

## Choose what Clippy remembers

- **Skip the next copy.** Hold **Option + Shift** and click the menu bar icon before you copy.
- **Pause history.** Hold **Option** and click the icon. Repeat to resume.
- **Exclude an app or a pattern.** Open **Preferences → Ignore** and choose **Applications** or **Regular expressions**.
- **Skip copies from other Apple devices.** Add `com.apple.is-remote-clipboard` under **Preferences → Ignore → Pasteboard types**.

Clippy skips items marked as transient, concealed, or automatically generated. Apps decide which markers to attach. To check what an app sends, copy a harmless sample and inspect it with [Pasteboard Viewer](https://github.com/sindresorhus/Pasteboard-Viewer). Add the relevant type to the ignore list.

## Performance improvements

Local benchmarks measured these changes in CPU time for individual tasks.

- **200 large text clips.** Preparing the clips and reading every preview dropped from **251 ms to 14 ms** with caching and fewer text scans.
- **999 history entries.** Fetching clipboard formats together cut read time from **423 ms to 62 ms**.
- **Sorted history.** Binary search cut the time to find a new clip’s position among 999 entries from **5.4 ms to 0.016 ms**.
- **Repeated URLs.** On macOS 15 and later, reusing saved rows took **28–40% less CPU time** than batching saves alone.

Clippy also removed the **200 ms delay** before the first search, formats highlights on demand, and skips unnecessary menu bar updates.

## Terminal settings

To pause history during a script, run the first command before copying and the second when you want Clippy to resume.

```sh
defaults write io.github.wannabeepolymath.Clippy ignoreEvents -bool true
# Copy the items you want to skip here.
defaults write io.github.wannabeepolymath.Clippy ignoreEvents -bool false
```

Clippy checks the clipboard every half second by default. If you often copy several items in quick succession, try checking every 100 milliseconds.

```sh
defaults write io.github.wannabeepolymath.Clippy clipboardCheckInterval -float 0.1
```

To restore the default interval, remove the override.

```sh
defaults delete io.github.wannabeepolymath.Clippy clipboardCheckInterval
```

## FAQ

### Why does Return copy an item without pasting it?

Return copies by default. Use **Option + Return** to paste once, or turn on **Paste automatically** under **Preferences → General**. If pasting still fails, allow Clippy in **System Settings → Privacy & Security → Accessibility**.

### What if another app or macOS already uses my shortcut?

Choose a different shortcut in **Preferences → General → Open**. To keep your current combination, check **System Settings → Keyboard → Keyboard Shortcuts** and reassign the conflicting action.

### Why does my shortcut stop working in password fields?

Some shortcuts also type a character. Try **Shift + Command + C**, or follow the [password field shortcut guide](docs/keyboard-shortcut-password-fields.md) to keep using your preferred keys.

### How do I bring back the footer?

Open Clippy and press **Command + Comma**, even if the preferences button is hidden. Under **Appearance**, enable **Show footer**.
