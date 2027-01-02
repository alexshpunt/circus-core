# Signing for Windows

Releases of Circus Core and [Circus](https://github.com/alexshpunt/circus-app) have signatures of one publisher. Without them, Smart App Control of Windows 11 blocks the programs where it is on. A signature does not remove each warning: SmartScreen also wants a program that many people already have.

Until the variable `WINDOWS_CERTIFICATES` of a repository has a certificate, its releases have no signature.

## How it works

1. GitHub builds the files without any access to the key.
2. A job of its own signs each program, library and PowerShell script that has no signature yet, and adds a timestamp. Signatures of Microsoft stay. [sign-windows](../.github/actions/sign-windows/action.yml) does this on Linux with [Jsign](https://ebourg.github.io/jsign/), in a fixed version with a fixed checksum.
3. The signed files are packed, and only then get their checksums.
4. A job on Windows unpacks what users get. [verify-windows](../.github/actions/verify-windows/action.yml) asks Windows about each signature, its publisher and its timestamp, and then the installer runs.
5. The release is published only if all of this passed.

Circus uses both actions from this repository, with a fixed commit. After a change of them, set the new commit in its `release.yml`.

The private key is in the cloud of [Certum](https://shop.certum.eu/open-source-code-signing-on-simplysign.html), in its service SimplySign, and cannot leave it. Jsign logs in there with the email address of the account and a one-time password, and sends the hash of each file. It makes the one-time password from the same secret as the app on the phone, the seed. So no person and no phone is necessary.

**The seed is as powerful as the key.** Who has it and the email address can sign as this publisher from any computer. Both are secrets of the GitHub environment `signing`, and only the job that signs gets them.

Certum does not document this way to sign, and a change of its service can stop it. Then releases stop too, see [below](#when-something-goes-wrong). Other projects use it in GitHub Actions, such as [Ghostex](https://github.com/maddada/ghostex/blob/main/docs/code-signing.md) and [ssign](https://github.com/Le-Syl21/ssign).

The certificate permits 5,000 signatures in a month. A release of Circus uses 7 and one of Circus Core 2, and each nightly run uses as many. The certificate is only for open source that is not sold: [Certum revokes it](https://support.certum.eu/en/code-signing-required-documents/) when the software is distributed commercially. Before Circus costs money, change to its Standard certificate, which signs in the same way.

| Run | Signature | Published |
|---|---|---|
| Push to `master`, or a start by hand there | real, or none before the setup | yes |
| Nightly, for the last commit of `master` | real, or the test certificate before the setup | no |
| Start by hand on another branch | test certificate | no |

To try a change, start `fork release` on your branch. The test certificate is made for one run, and its key is deleted with the runner.

## Set it up

The owner of the certificate does the steps 1 to 4 himself: they need his identity and his payment.

1. Make the connection between the person and the project public. Certum issues the certificate only if the page of the project shows it, such as a GitHub profile with the real name.
2. Order [Open Source Code Signing in the Cloud](https://shop.certum.eu/open-source-code-signing-on-simplysign.html). Pass the check of the identity, and send a utility bill with the name and the address of the project ([documents](https://support.certum.eu/en/code-signing-required-documents/)). Everybody sees the publisher `Open Source Developer` with the name of the person.
3. Activate the certificate ([guide](https://support.certum.eu/en/how-to-activate-code-signing-simplysign/)). Choose an RSA key: Smart App Control is said to refuse other keys.
4. Activate SimplySign ([guide](https://support.certum.eu/en/how-to-activate-simplysign-app/)). **Save the QR code before you scan it**, because the app does not show it again. Read its text with any QR reader: it is a link `otpauth://…?secret=…`, and the part after `secret=`, up to the next `&`, is the seed. Keep it in a password manager and delete the picture. If the QR code is gone, ask Certum for a new activation.
5. In both repositories, make the environment `signing`. Allow only the branches `master` and `develop` in Circus Core, and `main` and `develop` in Circus. The nightly runs on `develop`.
6. In both environments, set the two secrets. The command asks for the value, so that it is not in the history of the shell:

   ```sh
   gh secret set CERTUM_LOGIN --env signing -R alexshpunt/circus-core   # the email address of the account
   gh secret set CERTUM_SEED --env signing -R alexshpunt/circus-core
   ```

7. In both repositories, set the variable `WINDOWS_CERTIFICATES` to the certificate and its chain as PEM, the own one first. Set it last, because it turns signing on.

Start the nightly of both repositories by hand: it signs with the real certificate and publishes nothing. Then publish a release, Circus Core first. Circus carries the last Circus Core, and with a certificate it refuses one without a signature.

If the account has several cloud cards, the run stops and names their numbers. Then set the variable `CERTUM_CARD` to the right one.

## Renew

A certificate lives for a year, and Certum checks the person and the project again for the next one. The timestamps keep the files of the old one valid. Begin a month before it ends, then set `WINDOWS_CERTIFICATES` in both repositories, and `CERTUM_CARD` if there is a new card. Keep the name of the publisher exactly the same: the check compares it, and Windows collects trust for it.

When the certificate ended, the nightly fails and releases stop.

## When something goes wrong

- **The seed leaked, or somebody else signed**: [revoke the certificate](https://support.certum.eu/en/how-to-revoke-a-certum-code-signing-certificate/) in the account at Certum, from the time of the first foreign signature, and ask for a new activation of SimplySign, which gives a new seed. Older files with a timestamp stay valid. GitHub shows no signature that was made outside of it, so ask Certum for the list.
- **Certum refuses the login**: it takes each one-time password only once, so the action tries again after 40 seconds. If this fails too, check both secrets. Somebody can have activated SimplySign again, which can change the seed.
- **Certum or the servers for timestamps do not answer**: nothing is published. Start the release again later.
- **Certum changed its service**: look for a newer Jsign, and set its version and checksum in [sign.py](../.github/actions/sign-windows/sign.py).
- **A release must go out without a signature**: delete `WINDOWS_CERTIFICATES` in the repository. Smart App Control blocks such a release.

Everybody who can push to `develop` can change the workflow and so can sign. The same people can publish a release.
