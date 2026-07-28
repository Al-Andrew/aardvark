# Unify local, remote, and archived content as locations

Panels and file operations will interact with local directories, FTP sites, SMB shares, and archive contents through one location interface with per-session capabilities. This makes cross-provider navigation and transfers consistent while allowing each adapter to retain opaque identities and platform-specific path semantics. Archives initially support browsing, extraction, and creation rather than in-place editing, and shell working directories remain independent because not every location has a meaningful local path.
