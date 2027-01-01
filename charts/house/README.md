# The house in a Kubernetes cluster

This chart runs one copy of the [service](../../docs/design.md), with its settings and keys from one or two Secrets of yours and its pairing with Apple Home on a small volume. It opens no port in the cluster, apart from one for [lights on Z-Wave](#lights-on-z-wave) when you ask for it.

**The image and the chart are on GitHub:** `ghcr.io/oldsj/home-nextgen` and `oci://ghcr.io/oldsj/charts/house`. They come out when the owner starts [Publish](../../.github/workflows/publish.yml), whose summary names the image with its digest. Each image has the commit as its tag, and `gh attestation verify oci://IMAGE --repo oldsj/home-nextgen` says whether it was built here. Or build your own, from the root of this repo: `docker build -t registry.example/house .`

It was tried in a throwaway cluster, with the made-up house and a network card that leads nowhere. Not yet with Multus, a real network or a real device.

## What you need

- Kubernetes 1.29 or newer, and storage of the kind that a CSI driver gives.
- For Apple Home: [Multus](https://github.com/k8snetworkplumbingwg/multus-cni), and a network of it that puts a pod on your home network with a fixed address of its own.

## 1. The settings

Start from [the made-up house](../../examples/tide-cottage.toml). In a pod, some lines have to be like this:

```toml
listen = "127.0.0.1:7117"

[homekit]
listen = "192.0.2.7:7118"   # the pod's own address on the home network
announce_on = "net1"        # and the name that Multus gives that interface
state_file = "/var/lib/house/bridge.json"
setup_code_file = "/var/lib/house/setup-code"
# ... and the rest as in the example
```

- The pairing belongs in `/var/lib/house`. That is the volume, and the only place where the service can write.
- So does the file with parents' PINs, `file = "/var/lib/house/pins.json"` in `[pins]`, because the service counts wrong tries in it. Its secret doesn't belong beside it, but in the Secret: `house new-pin-secret ~/pin-secret` makes it on your computer, outside of any repo. It gets into the Secret with `--from-file="$HOME/pin-secret"`, and the settings call it `secret_file = "/run/house/pin-secret"`. Once both are there, `kubectl exec -it deploy/house -c house -- /house set-pin /run/house/house.toml NAME` sets a PIN and makes the file.
- Each key, token or password is a key of the same Secret, and the settings call it `/run/house/NAME`, such as `token_file = "/run/house/gull-bond-token"`.

```sh
kubectl create secret generic tide-cottage --from-file=house.toml --from-file=gull-bond-token
```

A Secret that something else makes, such as an operator for a password manager, is just as good. The chart only names it.

**The keys can have a Secret of their own,** so that the settings live in one place and the keys in another. Leave them out of the first one, and name the second in `keysSecretName`:

```sh
kubectl create secret generic tide-cottage --from-file=house.toml
kubectl create secret generic tide-cottage-keys --from-file=gull-bond-token
```

The settings still call each key `/run/house/NAME`. When a name is in both Secrets, or `house.toml` in the one with the keys, the pod doesn't start, and `kubectl logs deploy/house -c copy-secret` says which.

## 2. The values

[examples/cluster-values.yaml](../../examples/cluster-values.yaml) has them for the made-up house, and [values.yaml](values.yaml) explains each. Two are needed: `image` and `secretName`. A value that the chart doesn't know is refused.

```sh
helm install house oci://ghcr.io/oldsj/charts/house --version 0.3.0 -f my-values.yaml
```

## 3. Apple Home, once

The rules run now, but the pod isn't "ready", because there is no bridge for Apple Home yet. So don't use `--wait` the first time. This makes the bridge and prints its setup code:

```sh
kubectl exec deploy/house -c house -- /house new-bridge /run/house/house.toml
```

Within ten seconds the service finds it. If you already have a bridge from another computer, stop the service there for good, and [put its files on the volume](#the-pairing-file) instead.

## Changing the settings

The pod copies its Secrets when it starts, so afterwards: `kubectl rollout restart deploy/house`. The old copy stops before the new one starts, and with one mistake the new one doesn't start at all. So ask the one that still runs first. This changes nothing:

```sh
kubectl exec -i deploy/house -c house -- /house check /dev/stdin <house.toml
```

It knows only the key files that it started with, and calls a new one missing. It also can't speak for another version of the program. The check isn't part of the start: by then the old copy is gone, and the start itself refuses the same mistakes. It would even do harm, because it also says no when only Apple Home's files are wrong, and then the rules should still run.

## Never two at once

Two copies would both give orders to the same devices, and two with the same pairing break Apple Home. So there is one replica, no value for more, `Recreate`, and a volume that only one pod in the cluster can use (`ReadWriteOncePod`). What can still start two:

- **Another copy that this one doesn't know of:** a second release, another cluster, or the program on a computer. Set `stopped: true` here before you start one.
- **A computer that is cut off from the cluster but still runs.** Kubernetes waits. Whoever then deletes the pod with `--force`, or takes the volume away by force, has to be sure that this computer is off.
- **`accessMode: ReadWriteOnce`,** for storage that can't do better. Then two pods on the same computer can share the volume. That happens for some seconds when somebody deletes the pod by hand, and for good when somebody scales the Deployment by hand. The second one stays out of Apple Home, but its rules run.

## Is it well?

Both probes run the program itself inside the pod (`house alive` and `house ready`), so they need no open port.

- **Alive:** the API answers on the pod's own loopback address. When it doesn't for two minutes, Kubernetes restarts the service. A device, a Bond, a broker or Apple Home that is out of reach doesn't count.
- **Ready:** the bridge for Apple Home listens too. Nothing is restarted when it doesn't. But the Deployment shows it as not available, which is what Argo CD and most monitoring look at. After ten minutes, the service itself sends a [warning](../../docs/design.md#warnings-on-a-phone), if the settings have a phone for it.

**When the home network isn't there:** if Multus can't attach it, the pod doesn't start, and the rules don't run either. If the pod did start without it, such as without the annotation or with another name or address, the rules run without Apple Home. The service looks for the network every ten seconds, but Multus only adds it to a new pod. A restart of the container doesn't help. So look at why, and then delete the pod.

## Networks

The network policy is on by default. Nothing gets in, apart from [one pod](#lights-on-z-wave) if you name it, and only what `networkPolicy` lists gets out. The pod has no other way to the devices until you list them.

**It covers only the cluster's own network.** What goes over the interface from Multus passes no policy, in either direction. That interface is on your home network like any other device there: whoever is on it can reach the bridge's port, and the pod can reach everything on it. The service listens there for Apple Home, and for the questions that find the bridge, and nowhere else. To limit more, use the firewall or router of that network.

An address on the same network as that interface is reached over it, and no longer over the cluster's network. So a device there needs no entry. With some networks, such as Cilium, an address never means a pod or a computer of the cluster itself. For those, write whole rules under `more`.

## Lights on Z-Wave

[`zwave-lights`](../../docs/design.md#lights-and-plugs-on-z-wave-without-mqtt) runs as one more container in the pod with Z-Wave JS UI, because it only talks to that on the pod's own loopback address. It calls the service, so that one port has to be open for that one pod:

```yaml
zwaveLights:
  namespace: cottage-radio
  podLabels: { app.kubernetes.io/name: zwave-js-ui }
```

That makes a Service, `RELEASE-zwave-lights`, and the only rule in the policy that lets somebody in. Without `networkPolicy.enabled`, every pod in the cluster can knock there, and only the certificates keep it out. In the settings of this service:

```toml
[zwave_lights]
listen = "0.0.0.0:8770"
only_on = "eth0"                    # the cluster's interface. The home network gets no answer
keys_file = "/run/house/house.pem"  # a key of the Secret, like the others
```

`zwave-lights` then has `house = "RELEASE-zwave-lights.NAMESPACE.svc.cluster.local:8770"` in its own settings. Its container needs no right, no port and no disk that it can write to, and 32 MB are enough. Two things are easy to get wrong there:

- **Its key file** must be readable for its own user only, and a Secret in a pod with `fsGroup` is readable for the group. So it needs a copy step like the one [here](templates/deployment.yaml).
- **Never two copies.** So that pod's Deployment has to be `Recreate`.

## The keys

The program refuses a key, a password or a pairing that others may read. Kubernetes makes the files of a Secret readable for the group, or else the service couldn't read them. So at the start a small container copies them into the pod's memory, as files that only the service's own user can read. The service itself never sees the Secret.

The same goes for the volume. `fsGroupChangePolicy: OnRootMismatch` lets Kubernetes set it up only once. If something opens the files there anyway, the log says "other users may read it", and Apple Home is off until they are closed again: `chmod 600`, in the pod below.

## The pairing file

**Keep a copy of `bridge.json`.** Without it, the whole home has to be set up again. The volume stays when the release is deleted, but a disk can break. It is a secret, so keep the copy where your other secrets are.

The service's image has no tools, so this takes another pod, and the service has to stop first: set `stopped: true`. Then:

```yaml
apiVersion: v1
kind: Pod
metadata:
  name: house-files
spec:
  automountServiceAccountToken: false
  restartPolicy: Never
  securityContext:
    runAsNonRoot: true
    runAsUser: 65532
    runAsGroup: 65532
    fsGroup: 65532
    fsGroupChangePolicy: OnRootMismatch
    seccompProfile: { type: RuntimeDefault }
  containers:
    - name: files
      image: busybox:1.37.0-musl
      command: [sleep, "3600"]
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: { drop: [ALL] }
      volumeMounts:
        - { name: state, mountPath: /var/lib/house }
  volumes:
    - name: state
      persistentVolumeClaim: { claimName: house } # the name of the release
```

```sh
(umask 077; kubectl exec house-files -- cat /var/lib/house/bridge.json >bridge.json)              # a copy
kubectl exec -i house-files -- sh -c 'umask 077; cat >/var/lib/house/bridge.json' <bridge.json   # put it back
```

`setup-code` goes the same way. An old copy brings back controllers that were removed since. Delete the pod before you start the service again.

**A bridge can move to another address** with these two files, and nobody has to pair again. [check-house.sh](../../experiments/homekit/check-house.sh) tries it on one computer, with pretend devices and a controller that isn't ours: it pairs, the service stops, and a second one starts from copies of the files at another address and port. The same controller then reads there, switches a light and hears of a change. But it is told the new address. **Not tried: a real home hub,** which has to find it by itself from the announcement on the network.

**To unpair everyone,** use the same pod with the service's own image, `args: [forget-controllers, /settings/house.toml]` instead of `command`, and the Secret mounted at `/settings`.
