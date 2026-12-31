# Hyperion

My personal SSH, postgres, network, and file server. It is also my home gateway (router and
firewall) and runs the UniFi controller.

## Installation

On a fresh Debian 13 install with a `gns` user, connect both NICs to the switch, each by the MAC
address in its `.link` file:

- `wan` carries the uplinks as tagged VLANs: Metronet on VLAN 2 (`wan4`) and Comcast on VLAN 3
  (`wan6`). Put the switch port of each ISP's modem in its VLAN, untagged. The router takes nothing
  that comes in on `wan` with no tag, so the native VLAN of its switch port can stay the LAN.
- `lan-port` carries the LAN with no tag, and the guest networks (VLANs 20 and 21) and the old
  rXg's network (VLAN 10) tagged. The router's own interface on the LAN, `lan`, is a bridge with
  this port in it, so that m8r's container can be a host on the LAN too.

`gns` needs sudo. The Debian installer sets that up if you leave the root password empty; if you
set one, run `su -c 'apt-get install -y sudo && usermod -aG sudo gns'`, and log in again. Then run
this as `gns`:

```sh
sudo apt-get update && sudo apt-get install -y git &&
  sudo install -d -o gns -g gns /srv/hyperion &&
  git clone https://github.com/gregschmit/hyperion.git /srv/hyperion &&
  sudo /srv/hyperion/install
```

Keep the clone at `/srv/hyperion`: nginx serves `webroot/` from there, and services can't read
configs linked from `/home` or `/root`. `install` links each file in `src/` to the same path under
`/`, installs packages and UniFi OS Server, moves networking to systemd-networkd, and offers to
reboot. If it warns that no NIC has a MAC address from a `.link` file, fix the file and run it
again.

Before you reboot (decline `install`'s offer until then), take the old router off the LAN, and
point `schmit.net` and the subdomains that nginx serves at `209.173.223.178` and
`2603:300a:2161:ca01::1` in public DNS, and `gregschmit.com` and `www.gregschmit.com` at
`hyperion.schmit.net` on Cloudflare (see their nginx config for the settings). After the reboot,
restart the LAN switch, so clients get new addresses now. In UniFi, add the guest networks (VLAN
only, with IDs 20 and 21), each with a WiFi network that has client device isolation on. Then check
that:

- `networkctl` shows every link configured. Power-cycle the modem of an uplink that gets no
  address.
- `systemctl status ndppd` shows it running. Comcast's gateway routes none of the /56 to the
  router: it asks on its own LAN who has each address, and ndppd answers for the /64s of `lan`
  and `guest6` (see `ndppd.conf`). Without it, the router has IPv6 and its clients don't.
- LAN clients and guests get addresses, and reach the internet over IPv6 (e.g.
  `curl -6 -I https://ipv6.google.com`). Guests don't reach the LAN.
- nginx got its certificates (see `/var/log/nginx/error.log`).

## Updating

As `gns`, in `/srv/hyperion`: `git pull && sudo ./install`. `install` doesn't reload or restart
anything but m8r's container (see [m8r/README.md](m8r/README.md), "Updating"), so apply changes
with each service's own command. Package upgrades leave linked configs
alone and put the package's version beside the link (e.g. `/etc/nftables.conf.dpkg-new`); check it
for useful changes, then delete it.

To push from the server, add `gns`'s SSH key to GitHub, and run
`git remote set-url origin git@github.com:gregschmit/hyperion.git`.

## Turning IPv6 off

When the ISP's IPv6 is broken and dual-stack clients suffer, `ipv6 off` (or `disable`) makes them
use IPv4, and `ipv6 on` (or `enable`) brings it back. `ipv6` alone prints which it is. Off lasts
across reboots. It takes down `wan6`, and takes the IPv6 addresses off `lan` and `guest6`, so
guests on `guest6` (IPv6-only) lose the internet. The public AAAA records stay, so outside clients
try IPv6 first and have to fall back to IPv4. So do the programs in the containers
(`src/etc/containers/systemd/`), whose IPv6 addresses are fixed.

## Packet sizes on wan4

Metronet's line once started dropping packets over a size limit without saying so (1288 bytes, then
782), until a restart of their ONT fixed it. `mtu-test` sends 3 pings of each size from 576 to 1500
bytes to `wan4`'s gateway and to 1.1.1.1, and narrows the limit down to the byte. `mtu-test
<host>...` tests other hosts. Each run logs what it finds, so `journalctl -t mtu-test` shows how the
limit has changed.

While the line drops big packets, `wan4-mtu 576` (or another size under the limit) keeps everything
out `wan4` to that size, also across reboots, and `wan4-mtu off` stops it. `wan4-mtu` alone prints
the size, or off. Meanwhile, nftables.conf fits forwarded TCP to the size, and turns away QUIC,
which needs 1200-byte packets, so browsers use TCP at once. `mtu-test` still sees the real limit.

## m8r

m8r, in `m8r/`, runs coding agents on a schedule to maintain repos, with pages at
`m8r.schmit.net`. `install` builds its image and starts its container, and it runs nothing until
it has a task: [m8r/README.md](m8r/README.md) says how to deploy and use it. m8r and its agents
run in that one container (rootful podman), as an account that is nobody on the host. The
container is a host on the LAN, with a fixed IPv4 and IPv6 address (`172.31.0.2` and `::2` of
the LAN's prefix), and only the router (nginx) and its other containers reach it. The `m8r`
command gets you in: `m8r shell`.

## GPUs

The two RTX 3090s are for containers that run models. `install` adds NVIDIA's driver, with no X
(compute only), and its container toolkit, both from NVIDIA's repo (see
`src/etc/apt/sources.list.d/nvidia.sources`). dkms builds the kernel module for each kernel. After
the install that adds the driver, reboot: `nouveau` holds the cards until then. `nvidia-smi` then
lists both cards, and a container gets them with `podman run --device nvidia.com/gpu=all`, or one
of them with `nvidia.com/gpu=0`.

## Speech

m8r's voice page talks and listens with two models, each on a GPU of its own and in a container
of its own: `stt.service` (speech to text, `http://stt:8000`) and `tts.service` (text to speech,
`http://tts:8000`). Both are hosts on the LAN, like m8r's container and with the same rules:
fixed addresses (`172.31.0.3` and `.4`, and `::3` and `::4` of the LAN's prefix), and only the
router and its other containers reach them. So they take no key, and you try them from the router.
They speak OpenAI's API (`/v1/audio/transcriptions`, `/v1/audio/speech`).

All of it is in the two unit files, `src/etc/containers/systemd/stt.container` and
`tts.container`: which model runs, the other models that were tried, how to change to one, how to
set the voice, and how to tell the model the words to expect. What the models are given beside
that is in `src/etc/speech/`. `install` links the files; start the units once with
`sudo systemctl daemon-reload && sudo systemctl start stt tts`, and they start at each boot from
then on. The first start pulls the images (29 GB) and a model.

Each container has a limit on its RAM (`--memory` in its unit), so a model can't take what the
router and m8r's agents need. `sudo podman stats --no-stream` shows what each uses.

## Testing

`test/run` boots the router config in a Debian container with fake ISPs, LAN clients, and guests,
and checks it. It needs Docker. `KEEP=1 test/run` leaves the container running, and
`REPO=<path> test/run` checks another copy of the repo.

Docker Desktop's kernel can't run `guest-shaper`, so `test/run` skips the bandwidth checks there.
To run them, use a Debian VM, e.g. with Lima:

```sh
brew install lima
limactl start --name=hyperion-test template:debian-13
limactl shell hyperion-test sudo apt-get install -y docker.io
limactl shell hyperion-test sudo test/run
```

## Security

After a fresh install or a dist upgrade, check that:

- `sudo sshd -T` prints `passwordauthentication no` (see `/etc/ssh/sshd_config.d/hyperion.conf`).
- `/etc/nftables.conf` links into the repo, and `nftables.service` is enabled and active.

`gns` runs sudo without a password (see `src/etc/sudoers.d/gns`), so `gns`'s SSH key is the key to
the router. sudo takes that file only while root owns it, which `install` sees to. A pull that
changes the file makes it `gns`'s again: sudo then says so and asks for the password, until
`install` has run.

The Postgres password is in `/root/postgres_pw.txt`. `install` sets it when the file is missing or
the password no longer works, so to rotate it, delete the file and run `install`.

## OpenRGB Config on Physical Servers:

```sh
root@big-red:~# cat /etc/systemd/system/openrgb.service
[Service]
Type=oneshot
ExecStart=/usr/bin/openrgb -c ff0000 -m Direct

[Install]
WantedBy=multi-user.target
```
