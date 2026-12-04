# 内置 Live2D 模型资源

此目录存放随包内置的默认 Live2D 模型（小文件，git 提交，区别于 sherpa 大模型 gitignore 策略）。

**格式**：`ele_a0/model.model3.json`（`.moc3` + 纹理 PNG + 可选 motion / preview）。

**放置后生效链路**：
- dev：`cargo run` 经 `cwd/resources/models/...` 解析（命令 `get_builtin_model_path`）
- prod：NSIS 经 `tauri.conf.json` `bundle.resources` 的 `resources/models/**` 打包到
  `<resource_dir>/resources/models/...`，与 `sherpa.rs` 解析路径语义一致
- 前端首启空库时由 `ensureBuiltinModel()` 自动 seed 为内置默认模型（`origin='builtin'`，不可删）

**注意**：本目录不能为空 —— tauri-build 对不匹配的 glob 会直接报错
（`glob pattern ... path not found`），保留本 README 即满足 glob 匹配。

## 表情预设目录（`<模型目录>/expressions.json`）

情绪表情走**双通道**：`face`（脸部表情，pixi 内部表情队列）与 `gesture`（身体/手势，
独立 `Cubism4ExpressionManager`，挂在物理之后、`model.update()` 之前）。两者各自入队、
互不覆盖；`ParamMouthOpenY` 永不参与表情混合（口型只跟播放时钟）。

**格式**（键 = canonical 情绪；两个通道可只写其一；未使用的键可删）：

```json
{
  "model": "ele_a0",
  "presets": {
    "happy": { "face": "exp/exp_happy.exp3.json", "gesture": "exp/pose_heart.exp3.json" },
    "shy":   { "face": "exp/exp_shy.exp3.json" }
  }
}
```

- 路径相对 model3.json 所在目录；模板见 `expressions.example.json`。
- **可用键**（`src/live2d/emotion.ts` 为唯一事实源）：
  `neutral / happy / sad / angry / surprised / shy / thinking / sleepy`。
- **别名会自动归一化**，无需重复建键：`laugh→happy`、`fearful→surprised`、
  `disgusted→angry`（SenseVoice 侧）；`开心/难过/生气/害羞/脸红…`（中文）；
  `normal`、`unknown`、空串 = **无情绪** → 回落默认表情（注意与 `neutral`「平静」不同）。
- **没有本文件时**：系统会用模型自带 `Expressions` 的名字自动匹配上述键派生 face-only
  预设（如模型里就有 `happy`/`脸红`）；名字无情绪语义（如 `F01`）或未命中时不猜，
  通道保持停用并在日志写明原因。跨模型复制本文件请同步改 `model` 字段（不一致只告警）。
- 诊断：日志 `[Live2D] 表情预设就绪 / 双通道表情停用（原因）`，或读
  `Live2DManager.getExpressionPresetStatus()`。

