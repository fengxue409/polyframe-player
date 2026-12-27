/**
 * P60：按平台分流入口。
 * - desktop：原有 Tauri 桌面端（App.vue + 桌面桥接）；
 * - android：移动端壳（mobile/main.ts），复用 stores / lib 与部分视图。
 * 动态 import 让两个平台的产物互不拖累，桌面端行为保持原样。
 */
if (__PLATFORM__ === 'android') {
  void import('./mobile/main')
} else {
  void import('./desktop-main')
}
