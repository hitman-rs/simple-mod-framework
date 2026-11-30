# Chunk folders

SMFv2 content folders contained chunk folders within them, named the same as the game's RPKG files (e.g. `chunk0`). SMFv3 now handles partitions (chunks) transparently, meaning that mods can no longer specify partitions; as such, content folders can now contain any files or folders. To keep things organised similarly to before, the auto-upgrade process will rename chunk folders to the name of the game partition (e.g. `chunk0` to `super`), but you can use any structure you prefer.
