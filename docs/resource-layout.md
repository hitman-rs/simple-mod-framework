# Resource layout

The Glacier engine uses a system where resources are split across multiple partitions, often aligning with the selectable DLCs (e.g. each map in HITMAN 3 has its own partition). Resources in a partition can only access resources within the same partition, or any parent partitions.

SMF transparently handles this system, so mods do not need to worry about (and ordinarily do not have information about) partitions. At the end of deployment, SMF works out what partitions and patch files should be created and which resources should go in them, ensuring that everything works as intended.

Sometimes, resources are marked as "deleted" by game patches. The data for these resources still exists in the files, but the resources are no longer in use by the game and are inaccessible by other resources. SMF will not automatically make these available, as often deleted resources are incompatible with the latest game version or have other issues. If you want to directly use a deleted resource as it existed before the update, you can add it to `restoreResources` manually, and SMF will handle it as normal.
