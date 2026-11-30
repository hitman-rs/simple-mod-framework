# Dependencies

SMF now automatically computes the optimal layout of partitions and resources, ensuring that all resources are accessible from anywhere they are referenced. As such, the `dependencies` key is no longer needed and has no equivalent in SMFv3.

If you used the `dependencies` key to port deleted resources, or to port resources in a way that affected other game behaviour (e.g. by porting an older version of a resource into a lower chunk), your mod may work differently or not at all on SMFv3. For deleted resources, you can add their IDs to the new `restoreResources` key, which makes the given resources (and their recursive dependencies) available for referencing by other resources.
