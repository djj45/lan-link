export interface RemoteCapabilityDescriptor {
  id: string;
  title: string;
}

export class RemoteCapabilityRegistry {
  private readonly items = new Map<string, RemoteCapabilityDescriptor>();

  register(descriptor: RemoteCapabilityDescriptor): void {
    this.items.set(descriptor.id, descriptor);
  }

  listIds(): string[] {
    return Array.from(this.items.keys());
  }
}

export function createDefaultRemoteRegistry(): RemoteCapabilityRegistry {
  const registry = new RemoteCapabilityRegistry();
  registry.register({ id: "pointer", title: "触控板" });
  registry.register({ id: "screen", title: "实时画面" });
  registry.register({ id: "keyboard", title: "双模键盘" });
  registry.register({ id: "native_keyboard", title: "原生键盘" });
  registry.register({ id: "media", title: "媒体音量" });
  registry.register({ id: "deck", title: "快捷宏面板" });
  registry.register({ id: "clipboard", title: "双向剪贴板" });
  registry.register({ id: "files", title: "文件与拍照互传" });
  registry.register({ id: "computers", title: "切换电脑" });
  registry.register({ id: "diagnostics", title: "诊断日志" });
  return registry;
}
