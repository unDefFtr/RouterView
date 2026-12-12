/// <reference types="vite/client" />

import 'vue-router';
import type { Capability } from '@/api';

declare module 'vue-router' {
  interface RouteMeta {
    title?: string;
    fullScreen?: boolean;
    requiresAuth?: boolean;
    deviceScoped?: boolean;
    workspaceScoped?: boolean;
    guestOnly?: boolean;
    oidcCompletion?: boolean;
    capability?: Capability;
  }
}

declare module '*.vue' {
  import type { DefineComponent } from 'vue';
  const component: DefineComponent<{}, {}, any>;
  export default component;
}
