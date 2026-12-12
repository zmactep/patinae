# Patinae v0.5.5

For 0.5.4, I spent most of my time getting Patinae to run inside the documentation. For 0.5.5, I gave the monitor the day off. Every molecular image and animation in these notes came from Patinae running without a window.

## Highlights

### Run Patinae on a server

Run `patinae --headless figure.pml` over SSH and Patinae will execute the script and exit. Add `--stdin` to send more commands after the script finishes. Plugins keep working while Patinae waits for input.

**Headless sessions load the same plugins as the desktop app.** I loaded all five together on macOS, from the Hello example to Python, the raytracer, AI and IPC. You can list the plugins on your server with a single command.

```bash
printf 'capabilities plugins\n' | patinae --headless --stdin
```

The GPU still has a job. Here's what the raytracer produced in a single session with [figure.pml](https://github.com/zmactep/patinae/blob/v0.5.5/examples/headless/figure.pml) and a local copy of `4hhb.cif`.

![Hemoglobin as a cartoon and a molecular surface, with matching chain colors and the heme groups in gold](https://github.com/zmactep/patinae/releases/download/v0.5.5/headless.png)

To build the standalone runner without the desktop toolkit, run `make patinae-headless` and use `./target/release/patinae-headless figure.pml`. Rendering requires a compatible GPU.

### Smoother edges and more accurate surfaces

**SMAA 1x High** is the new default for the viewport and raster PNG exports. Look at the thin loop below the helix. From left to right, the same view is shown with antialiasing off, with FXAA and with SMAA.

![Enlarged detail of chain A of 4HHB with antialiasing off, FXAA and SMAA](https://github.com/zmactep/patinae/releases/download/v0.5.5/antialiasing.png)

SMAA also smooths edges against a transparent background. Try `set raster_antialias, fxaa` and `set raster_antialias, smaa` on your own scene.

Molecular surfaces now use the actual solvent probe radius. Rounding it up to a whole number of grid cells could make isolated atoms look too small. You can also request finer surface grids on large assemblies when GPU memory permits.

### Morph between two structures

The new `morph` command takes two selections and creates a molecular object with multiple coordinate states. The source supplies the atoms and bonds. With `steps=59`, the two endpoints and 59 intermediate states give you 61 states to inspect.

![Four synchronized morphs showing a rotating biphenyl ring, two Fc glycan conformations, a peptide loop and a protein guided by Cα atoms](https://github.com/zmactep/patinae/releases/download/v0.5.5/morph.webp)

Here are the [four examples](https://github.com/zmactep/patinae/tree/v0.5.5/examples/morph) from left to right. To try one, run `patinae play.pml` from its directory. Use `mstop` followed by `frame 31` to inspect the halfway point.

**Rotate one ring of biphenyl.** The teal ring stays fixed while the gold ring turns 60° around the central bond. Patinae uses an internal rotation, so the ring keeps its shape even halfway through the turn.

```pml
load source.mol2, start_pose
load target.mol2, end_pose
morph motion, start_pose, end_pose, steps=59
```

**Compare two Fc glycans.** I took the first eight sugar residues from chains E and F of 1IGT and aligned them on the first sugar ring. The same `morph` command matches all 100 heavy atoms. The first ring barely moves, but the C6 atom of mannose 7 ends up 6.56 Å from where it started.

**Keep a loop connected.** For residues 3–7 of 1FSD, I built a second pose by rotating the backbone around the line joining Cα3 and Cα7. The `loop` selection tells Patinae which residues can move. It closes the backbone against the fixed blue ends at every step.

```pml
morph motion, start_pose, end_pose, steps=59, loop=(start_pose and resi 3-7)
```

**Move a whole protein with just 28 Cα atoms.** The source is model 1 of 1FSD. The target contains only the Cα atoms from model 41, aligned to model 1. Each gold Cα carries the rest of its residue along. The final positions of the other 219 atoms are estimates.

```pml
morph motion, start_pose, end_pose, steps=59, anchors=ca
```

These are geometric interpolations. Reviewer 2 can still ask for a molecular dynamics simulation.

### Rotating 2,440,800 atoms

On my M4 Max, rotating 3J3Q in cartoon view was **2.20× faster** and used **33% less GPU memory** by the renderer's estimate. Once the file was loaded and the GPU initialized, the first frame took **0.42 seconds**, down from **3.28 seconds**.

![3J3Q in 0.5.4 and 0.5.5. Median frame time fell from 4.90 to 2.23 ms and estimated renderer GPU memory from 1,456 to 980 MiB](https://github.com/zmactep/patinae/releases/download/v0.5.5/performance.png)

Cartoons and ribbons now share vertices between adjacent triangles. The renderer reuses surface geometry, and on Metal it can skip parts of the cartoon hidden behind an opaque surface. That helps when you leave both representations on.

| Scene | Median frame (ms) | 95th percentile (ms) | Estimated GPU memory (MiB) |
| --- | ---: | ---: | ---: |
| 3J3Q · cartoon | 4.90 → 2.23 | 5.50 → 2.37 | 1,456 → 980 |
| 7KP3 · cartoon | 1.46 → 0.81 | 1.64 → 0.97 | 261 → 155 |
| 9UMB · cartoon and surface | 1.99 → 1.09 | 2.36 → 1.20 | 332 → 244 |
| 9UMB · surface | 0.90 → 0.65 | 1.13 → 0.76 | 179 → 179 |

Each row compares **0.5.4 → 0.5.5** on an Apple M4 Max with Metal at 1600 × 1200. I used FXAA and the Performance memory profile in both versions and ran four rotations of 240 frames per scene and version. These offscreen timings include CPU submission and waiting for the GPU. Memory figures cover GPU resources retained by the renderer.

## Other improvements

- **Picking.** Clicks now use the frame you saw when you pressed the mouse button. Recent picks keep track of which copy you selected in a biological assembly.
- **Ray tracing.** `ray` respects small viewports. Specify just the width or height to keep the viewport's aspect ratio.
- **Sessions.** PRS files now remember plugin settings, including per-object overrides. You can open and save a session on a machine without the plugin and recover its settings when you return to a machine that has it.

## Configuration and compatibility

Patinae 0.5.5 writes **PRS format 9** and reads sessions saved in 0.5.4. Keep a copy of the original if you still need to open it in 0.5.4.

Native plugins use **ABI 8** and **runtime wire version 24**. Rebuild them from matching 0.5.5 sources. IPC is available on macOS and Linux.

Existing `fxaa_enabled` settings still select FXAA or turn antialiasing off. The raytracer now uses `ray_antialias`. The old setting name `antialias` still works with a deprecation warning.

## Downloads

### Full packages

| Platform | Architecture | Installer | Portable bundle |
| --- | --- | --- | --- |
| macOS | Apple Silicon | [Patinae.dmg](https://github.com/zmactep/patinae/releases/download/v0.5.5/Patinae.dmg) | — |
| Windows | x64 | [Windows installer](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-setup-windows-x86_64.exe) | [Windows bundle](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-bundle-windows-x86_64.zip) |
| Windows | ARM64 | [Windows ARM64 installer](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-setup-windows-arm64.exe) | [Windows ARM64 bundle](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-bundle-windows-arm64.zip) |

### Standalone executables

| Platform | Architecture | Executable | Plugins |
| --- | --- | --- | --- |
| macOS | Apple Silicon | [Executable](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-macos-arm64.tar.gz) | [Plugins](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-plugins-macos-arm64.tar.gz) |
| Windows | x64 | [Executable](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-windows-x86_64.zip) | [Plugins](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-plugins-windows-x86_64.zip) |
| Windows | ARM64 | [Executable](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-windows-arm64.zip) | [Plugins](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-plugins-windows-arm64.zip) |
| Linux | x86_64 | [Executable](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-linux-x86_64.tar.gz) | [Plugins](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-plugins-linux-x86_64.tar.gz) |
| Linux | ARM64 | [Executable](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-linux-arm64.tar.gz) | [Plugins](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-plugins-linux-arm64.tar.gz) |

### Python and web

| Package | Download |
| --- | --- |
| Python wheels | [PyPI package](https://pypi.org/project/patinae/) or release assets |
| Web viewer (WASM + JS) | [patinae-web.tar.gz](https://github.com/zmactep/patinae/releases/download/v0.5.5/patinae-web.tar.gz) |

---

**Full Changelog:** [v0.5.4 → v0.5.5](https://github.com/zmactep/patinae/compare/v0.5.4...v0.5.5)
