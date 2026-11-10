import { describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import TopNavbar from './TopNavbar.vue';
import { useAuthStore } from '@/stores/auth';
import { deferred } from '@/test/deferred';

const navigation = vi.hoisted(() => ({ replace: vi.fn() }));

vi.mock('vue-router', () => ({
  useRoute: () => ({ meta: { title: '网络概况' }, name: 'device-dashboard', params: {} }),
  useRouter: () => ({ replace: navigation.replace, push: vi.fn() }),
  RouterLink: {
    props: ['to'],
    template: '<a class="router-link"><slot /></a>',
  },
}));

describe('TopNavbar', () => {
  it('shows the external display name, username, role, and provider', () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const auth = useAuthStore();
    auth.state = 'authenticated';
    auth.user = {
      username: 'alice@example.test',
      display_name: 'Alice Example With A Long Display Name',
      role: 'admin',
      session_kind: 'standard',
      auth_method: 'oidc',
      provider_name: 'Example Corporate Identity Provider',
      capabilities: ['read', 'manage_sessions'],
    };

    const wrapper = mount(TopNavbar, {
      global: {
        plugins: [pinia],
        stubs: { FeatherIcon: true, LiveIndicator: true, RouterLink: true },
      },
    });

    expect(wrapper.get('.avatar').text()).toBe('A');
    expect(wrapper.get('.identity').text()).toContain('Alice Example With A Long Display Name');
    expect(wrapper.get('.identity').text()).toContain('alice@example.test');
    expect(wrapper.get('.identity').text()).toContain('管理员 · Example Corporate Identity Provider 单点登录');
  });

  it.each([{ replacement: false }, { replacement: true }])(
    'only redirects a completed logout when still signed out (replacement: $replacement)',
    async ({ replacement }) => {
      navigation.replace.mockClear();
      const pinia = createPinia();
      setActivePinia(pinia);
      const auth = useAuthStore();
      const identity = { username: 'first', display_name: 'First', role: 'admin' as const,
        session_kind: 'standard' as const, auth_method: 'password' as const,
        provider_name: null, capabilities: [] };
      auth.user = identity;
      auth.state = 'authenticated';
      const pending = deferred<void>();
      vi.spyOn(auth, 'logout').mockImplementation(() => {
        auth.user = null;
        auth.state = 'anonymous';
        return pending.promise;
      });
      const wrapper = mount(TopNavbar, { global: { plugins: [pinia],
        stubs: { FeatherIcon: true, LiveIndicator: true, DeviceSelector: true } } });
      await wrapper.get('.popover button').trigger('click');
      if (replacement) {
        auth.user = { ...identity, username: 'second' };
        auth.state = 'authenticated';
      }
      pending.resolve();
      await flushPromises();
      if (replacement) expect(navigation.replace).not.toHaveBeenCalled();
      else expect(navigation.replace).toHaveBeenCalledWith('/login');
      wrapper.unmount();
    },
  );
});
