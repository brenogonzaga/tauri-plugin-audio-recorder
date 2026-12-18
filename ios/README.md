# iOS implementation

- `Sources/` is the Tauri plugin: `AVAudioRecorder`, the audio session and permissions.
- `Core/` is the framework-free logic (quality presets, file naming, level conversion), testable without a simulator:

```bash
cd ios/Core && swift test
```
