# Legal notes

**What this is.** A compatibility layer, of the kind of Wine, Proton or DXVK: our own code that answers the operating system and
graphics calls a program makes, so that a program its owner already has can run on other hardware. It is research on
interoperability, graphics and shader recompilation.

**What is not here.** No playable game: no game executable, code, shader, texture, model, sound, save or
screenshot. No console firmware or keys. Except for the approved compatibility inputs described below, no development kit files.
No vendor SDK or DLL: NVIDIA's files come from NVIDIA, under
its licences. The released program is built without NVIDIA's SDK and holds no NVIDIA code; the player downloads NVIDIA's files from NVIDIA.
The maintainer has confirmed redistribution permission for the specific `title.toml` and `bcpack-tables.bin` compatibility inputs bundled with the program,
and on 22 December 2026 extended the approved `title.toml` to the complete set of facts the program reads.
On the same day the maintainer approved five text files of `compat/` as inputs of the program (`rt_sites.toml`, `rt_walkers.txt`,
`subrender.toml`, `xess-camera-trace.txt`, `xess-serial-trace.txt`: facts about the program's build and its shader programs),
and on 26 December 2026 confirmed that they may be redistributed with it.
The released program is built without replacement shader programs.
The project's GPL applies to its own code; inclusion does not imply relicensing any third-party material. All other title data stays with the user.
See [docs/asset-policy.md](docs/asset-policy.md) for the exact-file enforcement.

**What you need.** A copy you obtained lawfully, on hardware you own. This project does not offer, host, link to or help to
find copies of games, and gives no help to get one without paying. Check what the law where you live, and the terms you agreed
to, allow: that is your responsibility.

**What this project does not endorse.** Piracy, the sharing of game files or dumps, the use of unreleased or leaked material,
cheating in online services, and any use against the rights of others. Issues and pull requests that ask for, link to or
attach such material are closed and removed.

**No affiliation.** Not affiliated with, authorised, sponsored or endorsed by any game developer or publisher, Microsoft,
NVIDIA, AMD or any other company. Names and trademarks belong to their owners and appear only where they are needed to say what
the software works with (a file name it looks for, an interface it implements).

**Contributions.** Only code you wrote or may license under the GPL. No decompiled or disassembled code, no confidential or
licensed development kit material, no game data, in any form: files, literals, tests, comments or issues.

**Rights holders.** If something here should not be here, open an issue that says what and why, without the material itself.
It is looked at first, and removed from the tree, and from the history where needed, if it should not be here.

**No warranty.** The software is provided as is, under [GPL-3.0-or-later](LICENSE), sections 15 to 17.

This page states the project's rules. It is not legal advice.
