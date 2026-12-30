# linux-packages.yml passes just the Rust workspace from the checked-out commit.
let
  pkgs = import <nixpkgs> { };
  clippy = pkgs.rustPlatform.buildRustPackage {
    pname = "clippy";
    version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).package.version;
    src = ../..;
    cargoLock.lockFile = ../../Cargo.lock;
    cargoBuildFlags = [ "--locked" "-p" "clippy" ];
    buildType = "debug";
    CARGO_PROFILE_DEV_DEBUG = "0";
    preUnpack = ''export HOME="$TMPDIR"'';
    nativeBuildInputs = with pkgs; [ pkg-config wrapGAppsHook4 ];
    buildInputs = with pkgs; [ gtk4 gtk4-layer-shell libxkbcommon ];
    doCheck = false;
  };
in
pkgs.testers.runNixOSTest {
  name = "clippy-hyprland";
  qemu.forceAccel = true;
  globalTimeout = 180;

  nodes.machine = { lib, ... }: {
    virtualisation = {
      cores = 2;
      memorySize = 4096;
      qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    };
    programs.hyprland.enable = true;
    xdg.portal.enable = lib.mkForce false;
    environment.systemPackages = with pkgs; [ clippy foot python3 wl-clipboard wtype ];
    users.users.alice.isNormalUser = true;
    services.getty = {
      autologinUser = "alice";
      autologinOnce = true;
    };
    environment.loginShellInit = ''
      if [ "$USER" = alice ] && [ "$(tty)" = /dev/tty1 ]; then
        export LIBGL_ALWAYS_SOFTWARE=1
        exec Hyprland -c /etc/hyprland.lua >/tmp/hyprland.log 2>&1
      fi
    '';
    environment.etc."hyprland.lua".text = ''
      hl.monitor({ output = "", mode = "preferred", position = "auto", scale = 1 })
      hl.config({ animations = { enabled = false } })
      hl.on("hyprland.start", function()
        hl.exec_cmd("python3 -u /etc/hyprland-test >/tmp/smoke.log 2>&1; echo $? >/tmp/smoke.status")
      end)
    '';
    environment.etc."hyprland-test".source = ./hyprland-test;
  };

  testScript = ''
    machine.wait_for_unit("multi-user.target")
    try:
        machine.wait_until_succeeds("test -e /tmp/ready-to-sleep", timeout=60)
        count = "cat /sys/power/suspend_stats/success"
        before = int(machine.succeed(count))
        machine.succeed("${pkgs.util-linux}/bin/rtcwake -m freeze -s 5", timeout=30)
        assert int(machine.succeed(count)) == before + 1, "guest did not suspend"
        machine.succeed("touch /tmp/resumed")
        machine.wait_until_succeeds("test -s /tmp/smoke.status", timeout=100)
        machine.succeed("grep -qx 0 /tmp/smoke.status")
    finally:
        print(machine.execute("tail -n 60 /tmp/hyprland.log /tmp/smoke.log")[1])
  '';
}
