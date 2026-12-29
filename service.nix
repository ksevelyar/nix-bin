flake: {
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.services.nix-bin;
in {
  options.services.nix-bin = {
    enable = lib.mkEnableOption "Nix Bin cache server";
    package = lib.mkPackageOption flake.packages.${pkgs.stdenv.hostPlatform.system} "server" {};
    listen = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:4224";
      description = "Address on which the cache server listens.";
    };
    storage = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/nix-bin";
      description = "Directory for cache storage.";
    };
    storageLimit = lib.mkOption {
      type = lib.types.str;
      default = "10GiB";
      description = "Maximum cache storage size, using KiB, MiB or GiB.";
    };
    skipSignedBy = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = ["cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="];
      description = "Upstream public keys whose signed paths are rejected; an empty list disables upstream skipping.";
    };
    environmentFile = lib.mkOption {
      type = lib.types.str;
      description = "Path to an environment file containing the server's environment variables.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.nix-bin = {
      description = "Nix Bin cache server";
      wantedBy = ["multi-user.target"];
      after = ["network.target"];
      path = [config.nix.package];
      serviceConfig = {
        DynamicUser = true;
        StateDirectory = "nix-bin";
        ReadWritePaths = lib.optional (cfg.storage != "/var/lib/nix-bin") cfg.storage;
        EnvironmentFile = cfg.environmentFile;
        ExecStart = lib.escapeShellArgs [
          "${cfg.package}/bin/nix-bin-server"
          "--listen"
          cfg.listen
          "--storage"
          cfg.storage
          "--storage-limit"
          cfg.storageLimit
          "--skip-signed-by"
          (lib.concatStringsSep "," cfg.skipSignedBy)
        ];
        Restart = "on-failure";
      };
    };
  };
}
