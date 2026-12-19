-- SPDX-License-Identifier: MIT
-- Only establishes a denied managed class; application policy stays in SeedDesk.
-- Built-in access rules also select "-"; they cannot widen this class later.
-- Core installs a weak reference. Keep the manager in this script's sandbox
-- for its whole lifetime, including clients added after Lua garbage collection.
seeddesk_camera_managed_clients = ObjectManager {
  Interest {
    type = "client",
    Constraint { "pipewire.client.access", "=", "seeddesk-camera-managed" },
  },
}
seeddesk_camera_managed_clients:connect("object-added", function (_, client)
  local props = client.properties
  local access = props["pipewire.access"]
  -- Portal/Flatpak/Snap policies are independent permission writers. Refuse
  -- their categories instead of acknowledging a class they could broaden.
  if access ~= "seeddesk-camera-managed" and access ~= "default" then return end
  if props["pipewire.sec.flatpak"] == "true" or props["pipewire.snap.id"] ~= nil
      or props["pipewire.access.portal.app_id"] ~= nil then return end
  client:update_permissions { ["any"] = "-" }
  Core.sync(function (error)
    if error ~= nil then return end
    if client.update_properties ~= nil then
      -- 0.5: existing pipewire.* properties cannot be changed by the remote.
      client:update_properties {
        ["pipewire.access.effective"] = "seeddesk-camera-managed",
        ["pipewire.access.seeddesk.camera-policy"] = "1",
      }
    else
      -- Audited 0.4.17 has no update_properties. Result zero is a notification
      -- on this client's own Client1, not a grant or a resource teardown.
      client:send_error(client["bound-id"], 0, "seeddesk-camera-default-deny-1")
    end
  end)
end)
seeddesk_camera_managed_clients:activate()
