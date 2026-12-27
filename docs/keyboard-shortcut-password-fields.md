# Open Clippy from a password field

If Clippy opens in a text editor but the same shortcut types a character in a password field, try a different key combination. On some keyboard layouts, **Option + C** enters a character, and a secure field may handle that keystroke itself.

## Try the default shortcut

1. Click the Clippy icon in the menu bar and press **Command + Comma**.
2. In **General**, set **Open** to **Shift + Command + C**.
3. Close preferences. Try the shortcut in a text editor, then in an empty password field. Press **Escape** to close Clippy without selecting anything.

If Clippy opens in both places, you can stop here. If it opens in neither, check **System Settings → Keyboard → Keyboard Shortcuts** for a conflict.

## Keep using Option + C

If you prefer the original keys, [Karabiner-Elements](https://karabiner-elements.pqrs.org/) can translate **Left Option + C** into **Shift + Command + C** before Clippy receives it.

This rule applies across apps. While it is active, **Left Option + C** opens Clippy wherever you would normally use it to type a character.

1. Leave Clippy's **Open** shortcut set to **Shift + Command + C**.
2. In Karabiner-Elements, open **Complex Modifications** and choose **Add your own rule**.
3. Paste the rule below and save it.

```json
{
  "description": "Open Clippy with Left Option + C",
  "manipulators": [
    {
      "type": "basic",
      "from": {
        "key_code": "c",
        "modifiers": {
          "mandatory": ["left_alt"]
        }
      },
      "to": [
        {
          "key_code": "c",
          "modifiers": ["left_command", "left_shift"]
        }
      ]
    }
  ]
}
```

Repeat the two-field test with **Left Option + C**. If you want that combination back for typing, disable the rule in **Complex Modifications**. Clippy will still open with **Shift + Command + C**.

[Back to the Clippy FAQ](../README.md#faq)
