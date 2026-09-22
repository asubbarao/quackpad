# Native file and folder pickers

Open SQL file (Cmd+O) and Save As (Cmd+Shift+S) use Tauri's native dialog
plugin. The command palette also exposes **Choose working folder** for the
selected pad. Open starts from the current file or working directory; Save As
suggests the current file or a name derived from the pad title. Both file
dialogs filter for `.sql` files.

Cancel returns without opening a pad, saving a file, or changing its working
directory. A successful selection continues through the existing pad file
operations, preserving revisions and file-conflict recovery. The frontend
does not introduce another filesystem implementation.

The native plugin is registered in the app and the main-window capability
allows only its open/save commands. The plain-browser mock returns a
cancelled selection; browser tests cannot prove native dialog behavior.

Validation for this change:

- `npm run build`: passed.
- `cargo build -p quackpad`: passed with the native dialog dependency.
- `npm run test:ui`: passed, including existing editing, file-independent
  canvas, conflict, keyboard, repair, and handoff scenarios.
- Packaged native Open: verified the macOS `open-panel` sheet after Cmd+O;
  the user then selected `ducklake_extract.sql`, which appeared as a pad tab
  with its SQL loaded. Further UI automation stopped when the user took over.
- Save As and folder selection: included in the compiled app; separate live
  checks remain. No claim that browser mocks verified these dialogs.

The test runner also now stops its preview server when Chromium startup
throws, and the feature-board test checks the newly added feature's content
instead of assuming the total number of features can never grow.
