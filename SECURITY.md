# Security policy

## Reporting a vulnerability

Please do not open a public issue for a security problem. Use GitHub's private reporting instead: on the repository page, **Security** → **Report a vulnerability**.

Say what you did, what happened and what you expected, with the version (`basalt-control --version`) and the operating system. You should get an answer within a week. This is a personal project maintained in spare time: there is no bounty.

## Supported versions

Only the latest release gets fixes.

## What counts

Basalt Control is meant for a machine and a network you trust. Its security model, and what the access token allows by design, are described in the "Security" section of the [README](README.md#security). A report is welcome for anything that goes beyond it, for example:

- an action on the API or the relayed console without the token or a valid session;
- reading, writing, deleting or running something outside the model store and the Basalt release with the token alone;
- running code written by a model, or passing free arguments to the converter, while `config.json` does not allow it;
- a way for a web page of another site to act through a signed-in browser.

Problems in Basalt itself belong to its own project.
