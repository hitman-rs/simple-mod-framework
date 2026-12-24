# New features

All the hassle from migrating from SMFv2 to SMFv3 is not without reward! Version 3 comes with a variety of new features to make modding much less error-prone and much more capable.

## There are no chunks

In SMFv3, there are no chunks as far as mods are concerned! You no longer have to worry about [dependencies](dependencies.md) or the packagedefinition file, and you no longer need to organise your content folders into [chunk folders](chunk-folders.md). Just put all your files in your content folder, and SMF will [work out](../resource-layout.md) where everything should go and how to ensure everything works!

## Expanded mod options

[Mod options](../manifest-format.md#modoption) now support hierarchical groups, custom inputs (strings, numbers, colours) and dynamic conditions which let you build proper options interfaces for your mod.

Plus, you can now [substitute](../content-file-substitution.md) the values of mod options directly into your content files - add a colour option to your mod, and you can reference it directly in an `SColorRGB` or `SColorRGBA` property with no scripting or multiple content files required.

## All-new capabilities

You can now create [custom enum variants](../custom-enum-variants.md), include [SDK mods](../sdk-integration.md) with your mod, modify [sound definitions](../special-file-types/sounddefs.patch-json.md) and [behaviour trees](../special-file-types/behavior.txt.md), [conditionally deploy](scripting-and-conditions.md) content based on other mods' enabled options and more!

## Helpful checks

SMFv3 now produces a variety of warnings and errors for situations that cause issues. Don't ignore these! In just the development process alone these caught dozens of real problems with popular mods which had gone unnoticed in SMFv2, like game crashes, infinite loading screens and broken features.

Unlike in SMFv2, there are **no incorrect or invalid warnings** in SMFv3. If it says your mod contains an unnecessary file, or that a reference is missing and won't work, it's correct and the game will act accordingly.

## Support for every game, and every device

SMFv3 now supports every game in the WoA trilogy - HITMAN™ (2016), HITMAN 2 and HITMAN 3 - as well as 007 First Light! Mods can even support multiple games if they so choose, thanks to SMF's new flexibility with options and conditions.

There is now also native Linux support, allowing users on Steam Deck as well as desktop Linux to use the framework seamlessly!

## Multilingual support

The framework now supports every language across the WoA trilogy and 007 First Light, and mods can now be translated into those languages too! To help out, you can contribute to SMF's translations on [Crowdin](https://crowdin.com/project/simple-mod-framework), and to translations for mods by using the in-app [translation tool](../mod-translation.md).
