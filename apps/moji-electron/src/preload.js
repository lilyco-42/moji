'use strict';
// 预加载只暴露三个最小能力：深链订阅、版本号、打开外部链接。
// 不暴露 ipcRenderer 本体——那等于把后端通道整个交给页面。
const { contextBridge, ipcRenderer } = require('electron');

/** @type {Array<(url: string) => void>} */
const listeners = [];

ipcRenderer.on('moji:deep-link', (_event, url) => {
  for (const fn of listeners) {
    try {
      fn(url);
    } catch (err) {
      console.error('[moji] 深链处理抛错：' + err.message);
    }
  }
});

contextBridge.exposeInMainWorld('moji', {
  onDeepLink(fn) {
    if (typeof fn !== 'function') return () => {};
    listeners.push(fn);
    return () => {
      const i = listeners.indexOf(fn);
      if (i >= 0) listeners.splice(i, 1);
    };
  },
  version: () => ipcRenderer.invoke('moji:version'),
  isDesktop: true,
});
