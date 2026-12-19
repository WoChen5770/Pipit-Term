# Shared buttons

All application action buttons use `pipit_ui_controls::Button`. Color variants,
disabled/loading states, callbacks, keyboard activation and menus remain GPUI
button behavior.

- Height: 28 px (26 px in compact mode), following the global font scale.
- Horizontal padding: 10 px; icon-only buttons are square.
- Radius and 12 px label typography follow the application style settings.
- Chinese action labels must be at most four characters. Write a concise action
  rather than truncating static copy; dynamic Chinese names have a four-grapheme
  fallback with the full name in the tooltip and accessibility label. English
  translations and technical identifiers retain their spelling.
- Use `.label(...)` for visible action text, `.icon(...)` for icons and
  `.tooltip(...)` for supplementary descriptions or shortcuts.
- `preserve_layout()` is only for structural navigation rows, branding and
  status-bar controls whose geometry is owned by their container. Native macOS
  window controls keep their platform-specific appearance.
