# Welcome blossom

## Intent

The first thing a new user sees should be Clovy's own mark coming alive. On the
welcome step of first-run onboarding, the Clovy blossom opens from a closed
bud, its colours keep flowing, and "Welcome to Clovy" with **Get started**
rises in beneath it.

## Decisions

- **Look: Depth wave.** The user picked the Depth wave colour flow from the
  blossom studio (`~/yoji-blossom-demo/variants.html`): the Hibiscus form and
  Mossline palette, with light sweeping from the front of the flower to the
  back. The bar is pixel-exact: the same frame as the studio's live renderer
  at the same size, moment and sample count.
- **Our own renderer.** `src/mossline/onboarding/blossom.ts` builds the mesh,
  motion and colour tables itself and draws them with WebGL2. It imports no
  studio file. It computes the same model the studio does, so the output is
  identical. The 210-value brightness band is the one piece carried over as
  data.
- **Placement.** The blossom replaces the row of agent faces on the welcome
  step; the faces stay on the next step. Title, line and button are unchanged.
- **Motion.** A 1.6 s bloom: petals open one after another from a bud, the
  canvas fades and scales up, and the text rises in as it finishes. Then the
  14 s colour loop runs until the step is left. Drawing stops while the window
  is hidden.
- **Fallbacks.** With Reduce Motion on, the open flower is drawn once, still.
  Without WebGL2 (or float render targets), the existing Clovy app tile shows.

## Approaches considered

1. Play a pre-rendered video of the studio. Cheap, but not live, and it would
   be blurry or heavy at Retina sizes. Rejected.
2. Ship the studio's own files. Rejected: that code isn't ours to ship.
3. **Write our own renderer of the same model (chosen).** Live, sharp at any
   size, about 20 KB, no new packages.

## Verification

- Against the studio, Depth wave at 1024 px, every 0.1 s of the 14 s loop, at
  1 and 2 samples per side: 0 of 293,601,280 pixels differ.
- The other three flows (symmetric radial, orbit, spiral) also match the
  studio with 0 pixels differing across 57 frames each.
- The mesh, motion values, band and colour ramp are bit-identical to the
  studio's.

## Out of scope

- The other onboarding steps, the app icon and the sign-in screens.
- A choice of flow in Settings.
