这里保留 crates.io 发布包的 `src`、`Cargo.toml`、说明和许可证。两个本地依赖一起使用，
不修改 Cargo 缓存。更新时与下列版本对比即可找到 Winc 的改动：

- `swash` 0.2.10（`6c2499c2d826531388872b2268718aed907a39bd785ab0dcfe57fab26283f92e`）：
  `Cargo.toml` 使用 Skrifa 0.44；`src/scale/{mod,hinting_cache}.rs` 允许为整个
  `ScaleContext` 设置 `HintingOptions`，包括缓存槽位复用时。默认设置不变。
- `cpui-render` 0.1.1（`3e7bb05e81fd60f60b2c22d2c90450c9916a0e26bcb5923789cc9c9e5dbfb6d1`）：
  `Cargo.toml` 指向本地 Swash。仅 Linux 在 `src/text/glyphs.rs` 选择自动微调和
  `SmoothMode::Light`，在 `src/renderer.rs` 对深浅背景都使用 1.10 的覆盖率指数。

只选 `Light` 时，带 TrueType 指令的字体仍可能使用内置指令。用 Droid Sans Mono 在
14–17 px 下对照 Chromium 和 FreeType 的 `FT_LOAD_TARGET_LIGHT`，特别检查重复的
`t` 和 `f` 在不同水平位置的顶端和横画。保留原始字符格宽度，不对字距取整。
