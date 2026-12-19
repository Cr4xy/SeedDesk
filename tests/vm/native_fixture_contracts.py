"""Thin fixture test bridge to the real case-owned native tracker."""
import copy


class NativeFixtureBridge:
    def __init__(self, world):
        self.world = world
        self.tracker = world.adapter.native_leases

    def acquire(self, instance):
        """Publish the controlled endpoint's launch across a real armed watch."""
        world = self.world
        current = world.shape.desktop
        baseline = copy.deepcopy(current)
        baseline["launches"] = [row for row in baseline["launches"]
                                if row["serial"] != instance.launch_serial]
        baseline["windows"] = [row for row in baseline["windows"]
                               if row["launch_serial"] != instance.launch_serial]
        baseline["launches_total"] = len(baseline["launches"])
        baseline["windows_total"] = len(baseline["windows"])
        watch = self.tracker.begin(instance.application, baseline, world.deadline())
        watch.dispatching()
        acquired = watch.await_instance(deadline=world.deadline())
        if acquired.launch_serial != instance.launch_serial or acquired.window != instance.window:
            raise AssertionError("the fixture published another canonical launch")

    def require_native(self, instance, *, deadline):
        return self.tracker.require(instance, deadline)

    def await_native_exit(self, instance, *, deadline):
        return self.tracker.await_exit(instance, deadline)

    def require_native_retired(self):
        return self.tracker.require_retired()
