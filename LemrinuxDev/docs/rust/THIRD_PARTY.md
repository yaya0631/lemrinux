# Third-party references (Lemrinux)

Motion constants and surface styling are adapted from these projects.
No code is copied verbatim; values and formulas are re-implemented.

- **shayann07/liquidglass** (Apache-2.0, see its NOTICE): press/release
  spring fits (press 1.04 swell, ~4-10 % release bounce), glow 90/260 ms,
  "materialize" curves in 320 ms `cubic-bezier(0.05, 0.7, 0.1, 1)` and out
  240 ms `cubic-bezier(0.3, 0, 0.8, 0.15)`.
  https://github.com/shayann07/liquidglass
- **al1h3n/liquid-rust** (MIT OR Apache-2.0): squircle SDF, bevel slope,
  Snell refraction with dispersion and frost pyramid, and the closed-form `Spring`.
  https://github.com/al1h3n/liquid-rust
