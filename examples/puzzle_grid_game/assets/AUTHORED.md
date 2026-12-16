`authored.json` is an original, hand-authored finite orthogonal Tiled-format fixture.
It has not been exported or round-tripped through the Tiled editor. Its two logical
IDs are mapped to the existing game's wall/floor autotile rules; its image name is
metadata only and is not loaded. Tab cycles to this board after the three generators.

The player stays at (1,1), as in every existing puzzle mode. The exit (6,2) is
within sight radius but initially occluded; carving row 1 with Space opens the
sight line and triggers the existing one-shot solve sequence. The long floor
corridor validates PathGrid import separately; it is not a new walking mechanic.
