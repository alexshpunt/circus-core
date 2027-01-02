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

The private key is in a hardware module of Azure Key Vault and cannot leave it. There is no stored secret: GitHub proves to Azure which repository and which environment a job has, and the job gets a token that ends after an hour.

| Run | Signature | Published |
|---|---|---|
| Push to `master`, or a start by hand there | real, or none before the setup | yes |
| Nightly, for the last commit of `master` | real, or the test certificate before the setup | no |
| Start by hand on another branch | test certificate | no |

To try a change, start `fork release` on your branch. The test certificate is made for one run, and its key is deleted with the runner.

## Set it up

The owner of the certificate does the steps 1 and 3 himself: they need his identity and his payment.

1. Order an IV code signing certificate for an individual from [SSL.com](https://www.ssl.com/products/software-integrity/code-signing/iv/), with the delivery into an own cloud HSM. The name of the person becomes the publisher that everybody sees.
2. In Azure, make a key vault of the tier Premium, with access through roles and with protection from deletion. In it, make a certificate with an issuer that is not integrated, the type `RSA-HSM`, 3072 bits or more, and a private key that cannot be exported. Take its signing request ([guide](https://www.ssl.com/how-to/generate-a-certificate-signing-request-in-azure-key-vault/)). Use RSA: Smart App Control is said to refuse other keys.
3. Give SSL.com the signing request and the proof that the key is in the hardware module, and pass the check of the identity.
4. Merge the certificate that comes back into the one in the vault.
5. Register an application in Microsoft Entra ID without a password. Give it two federated credentials, for these subjects, with the audience `api://AzureADTokenExchange`:
   - `repo:alexshpunt/circus-core:environment:signing`
   - `repo:alexshpunt/circus-app:environment:signing`
6. Give the application the roles Key Vault Crypto User and Key Vault Certificate User, only for this vault. Send the audit log of the vault to a storage.
7. In both repositories, make the environment `signing`. Allow only the branches `master` and `develop` in Circus Core, and `main` and `develop` in Circus. The nightly runs on `develop`.
8. In both repositories, set these variables. None of them is a secret:

   | Variable | Value |
   |---|---|
   | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID` | of the application |
   | `SIGNING_VAULT`, `SIGNING_KEY` | the names of the vault and of the certificate in it |
   | `WINDOWS_CERTIFICATES` | the certificate and its chain as PEM, the own one first. Set it last, because it turns signing on |

Begin with Circus Core and publish a release of it. Circus carries the last Circus Core, and with a certificate it refuses one without a signature.

## Renew

A certificate lives for at most 458 days. The timestamps keep the files of the old one valid. Repeat the steps 2 to 4 before it ends, then set `WINDOWS_CERTIFICATES` in both repositories. Keep the name of the publisher exactly the same: the check compares it, and Windows collects trust for it.

When the certificate ended, the nightly fails and releases stop.

## When something goes wrong

- **Somebody else signed**: remove the federated credentials at once, so that nobody can sign. Read in the audit log of the vault when the key was used and compare it with the release runs. Then ask SSL.com to revoke the certificate from the time of the first foreign signature. Older files with a timestamp stay valid.
- **The key or the vault is gone**: a deleted vault can come back for 90 days. After that, make a new key and ask for the certificate again.
- **Azure, SSL.com or the servers for timestamps do not answer**: nothing is published. Start the release again later.
- **A release must go out without a signature**: delete `WINDOWS_CERTIFICATES` in the repository. Smart App Control blocks such a release.

Everybody who can push to `develop` can change the workflow and so can sign. The same people can publish a release.
