# Migration from SMFv2

SMFv3 introduced a number of breaking changes, some of which require manual changes to adapt to.

The process for adding a mod via the _Add a Mod_ button automatically migrates older mods as best it can. In general, most SMFv2 mods will work fine on SMFv3 with no manual changes. However, some cleanup is required internally if you intend to work any further on the mod. Consult the other pages in this section for explanations of these changes.

After using _Add a Mod_ to automatically upgrade your mod, you should focus on the following areas for **manual** changes:

* [mod-ids.md](mod-ids.md "mention")
* [option-ids.md](option-ids.md "mention")

You should also strongly consider migrating to the [GitHub template](../mod-template.md) if you haven't already - it gives both you and the users of your mod a much better experience.

{% hint style="warning" %}
Don't bother trying to update mods from SMFv2 to SMFv3 manually (e.g. by editing the manifest yourself, or getting an AI to do it). It will take a long time and will almost certainly result in issues (which may be subtle and hard to notice), such as SMFv3 ignoring large or small parts of your mod without warning because of incorrect syntax or renamed options.

The automatic upgrade process that the _Add a Mod_ button applies will keep as much behaviour as possible the same, and is the only supported way to migrate a mod from from SMFv2 to SMFv3. If a mod fails to upgrade, this is due to an issue in the SMFv2 mod, and should be corrected before upgrading it to SMFv3.
{% endhint %}

Also check out the [new features](new-features.md) available in SMFv3, many of which will make modding significantly easier!
