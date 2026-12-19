-- SeedDesk managed clients receive grants only from their native manager.
-- 0.4 uses the first matching rule: prepend before 90-enable-all loads it.
table.insert(default_access.rules, 1, {
  matches = { { { "pipewire.client.access", "=", "seeddesk-camera-managed" } } },
  default_permissions = "-",
})
load_script("seeddesk-managed-client.lua")
