# Supply the package through your flake inputs or an overlay.
{ volnaPackage, ... }:
{
  systemd.services.volna = {
    description = "Volna music gateway";
    wantedBy = [ "multi-user.target" ];
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    environment.VOLNA_BIND = "127.0.0.1:8080";
    serviceConfig = {
      ExecStart = "${volnaPackage}/bin/volna";
      DynamicUser = true;
      # Provision separately with mode 0600; never copy secrets into the Nix store.
      EnvironmentFile = "/run/volna/outbound.env";
      Restart = "on-failure";
    };
  };
}
