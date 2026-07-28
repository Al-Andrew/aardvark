# Dogfood a versioned C plugin ABI

Aardvark will expose a versioned C ABI for trusted in-process DLL/SO plugins and ship FTP, SMB, and archive support through that same interface. A C contract built from opaque handles, explicit ownership, and append-only function tables avoids Rust ABI instability and lets plugins use multiple systems languages; bundled providers battle-test the contract before ABI v1 is frozen. Native plugins cannot define arbitrary UI or be sandboxed, while Lua 5.4 separately supports commands, events, and host operations for simpler extensions.
