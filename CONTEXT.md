# Aardvark

Aardvark is a keyboard-driven file management environment that brings local, remote, and archived content into a dual-panel workflow alongside an interactive shell.

## Language

**Location**:
A browsable hierarchy of entries, such as a local directory, an FTP site, an SMB share, or an archive.
_Avoid_: Filesystem, source

**Panel**:
One of the two primary views used to navigate a location and select entries.
_Avoid_: Pane, browser

**Entry**:
A named child of a location that may represent a file, directory, link, or provider-specific object.
_Avoid_: Item, node

**File operation**:
A user-requested transfer or mutation involving entries, including copy, move, rename, create, delete, extract, or archive creation.
_Avoid_: Task, action

**Shell session**:
An interactive session with the user's configured shell, displayed alongside the panels.
_Avoid_: Command prompt, console

**Preview**:
A read-only representation of an entry intended for quick inspection without opening an external program.
_Avoid_: Viewer

**Command**:
A named operation that can be invoked from a shortcut, menu, command palette, or script.
_Avoid_: Action
