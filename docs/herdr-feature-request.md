# Feature request for Herdr: drag highlighted terminal text into a mod

Drafted Nov 24 2026 against Herdr 0.1.18 on macOS. Send it through Herdr's
own feedback window (`app.feedback`), which sends nothing until you click Send.

---

**Drag highlighted text out of a terminal, and let mods take dropped text**

I'm building a layout mod that shows code beside an agent's terminal. The idea
is to highlight a few lines the agent printed and drag them onto a line in the
mod, the way you can drag text between macOS apps.

What already works in 0.1.18:

- `on_window_mouse_move` and `on_window_mouse_up("left")` on the mod's root see
  a drag that a terminal owns, including the release over the mod.
- `terminals()` shows the selection's cells live.

So a mod can tell "a drag started in a terminal and ended over me". Three
things are missing to make it feel right:

1. **Dragging a highlight.** Pressing on an existing selection starts a new
   one, so the highlight disappears and then follows the mouse. Please make a
   press on a selection followed by a drag keep the selection where it is,
   show a hand pointer, and drag its text (as macOS text views do). Dropping on
   a terminal could paste it there, and dropping on a mod element would hand
   the text to the mod.

2. **Dropped text for mods.** `on_drop` gives `event.paths` for files only.
   Please also give `event.text` when the drag carries text: from a terminal
   selection, and from a mod's own drag source (a `drag_text(text)` beside
   `drag_paths`).

3. **Reading a selection's text.** Mods get the selection's cells but not its
   text. `hc read` doesn't help: its lines didn't line up with the view's
   selection rows (2 rows off in one test and more than 10 in a later one, in
   the same terminal). Please add the selected text to `terminals()` /
   `focused()`, or a command that returns it, the same text `terminal.copy`
   would copy.

Today's workaround: remember each terminal's selection at every mouse release.
When a drag that started on that selection ends over the mod, select those
rows again with `terminal.select` and `terminal.adjust_selection`, run
`terminal.copy`, read the clipboard and write the old clipboard text back.
It works, but the highlight flickers during the drag, and the clipboard API
is text-only, so an image on the clipboard is lost. With 1 and 2, no
workaround is needed. With 3 alone, the clipboard is left alone.
