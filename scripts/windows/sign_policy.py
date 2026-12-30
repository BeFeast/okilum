"""The Authenticode policy a Windows build embeds, its record and the transition guard (#3921).

The app and the Sync supervisor read four build-time values (#3317, #3917):
OKILUM_WINDOWS_SIGN_SUBJECT and OKILUM_WINDOWS_SIGN_ISSUER_CHAIN name this
build's publisher (RFC 2253) and its issuer chain (a JSON array, leaf issuer
first); OKILUM_WINDOWS_SIGN_TRANSITION_SUBJECT and
OKILUM_WINDOWS_SIGN_TRANSITION_ISSUER_CHAIN, in the same formats, name the other
side of a publisher or issuer-chain change. A blank value is unset.

Each build records its exact policy (`sign-policy.json`, beside the release's
`signing.json`) and publication keeps it in `builds/<build>/release.json`. The
next build compares its policy with the newest beta's record: a changed
publisher or chain must be a two-release transition, where the last outgoing
release named the incoming policy and the first incoming release names the
outgoing one (scripts/syncthing/README.md). Without that, helper refresh fails
closed and the old background task keeps running.
"""
import json

SCHEMA = 1
ENV = {'subject': 'OKILUM_WINDOWS_SIGN_SUBJECT',
       'issuer_chain': 'OKILUM_WINDOWS_SIGN_ISSUER_CHAIN',
       'transition_subject': 'OKILUM_WINDOWS_SIGN_TRANSITION_SUBJECT',
       'transition_issuer_chain': 'OKILUM_WINDOWS_SIGN_TRANSITION_ISSUER_CHAIN'}
FILE = 'sign-policy.json'
README = 'scripts/syncthing/README.md'


def chain(value):
    """A complete issuer chain as the app parses it: 1-16 non-empty names."""
    try:
        names = json.loads(value)
    except ValueError:
        raise ValueError('Authenticode issuer chain is not a JSON array') from None
    if (not isinstance(names, list) or not 1 <= len(names) <= 16
            or not all(isinstance(name, str) and name.strip() for name in names)):
        raise ValueError('Authenticode issuer chain must be a JSON array of 1-16 names')
    return [name.strip() for name in names]


def check(policy):
    """Both transition halves or neither, beside a configured policy that differs from it."""
    if not isinstance(policy, dict) or set(policy) != set(ENV):
        raise ValueError('Malformed Authenticode policy')
    if not all(isinstance(value, str) for value in policy.values()):
        raise ValueError('Malformed Authenticode policy')
    policy = {name: value.strip() for name, value in policy.items()}
    if bool(policy['transition_subject']) != bool(policy['transition_issuer_chain']):
        raise ValueError('OKILUM_WINDOWS_SIGN_TRANSITION_SUBJECT and _ISSUER_CHAIN must both be set, or neither')
    if policy['transition_subject']:
        if not (policy['subject'] and policy['issuer_chain']):
            raise ValueError('An Authenticode transition needs this build\'s own publisher and issuer chain')
        chain(policy['issuer_chain'])
        chain(policy['transition_issuer_chain'])
        if same(main(policy), transition(policy)):
            raise ValueError('The Authenticode transition names this build\'s own policy')
    return policy


def from_env(env):
    """The policy a build embeds; blank stays blank."""
    return check({name: env.get(variable) or '' for name, variable in ENV.items()})


def record(policy):
    return {'schema': SCHEMA, **check(policy)}


def load(data):
    """A recorded policy, or ValueError."""
    if not isinstance(data, dict) or data.get('schema') != SCHEMA:
        raise ValueError('Unknown Authenticode policy record')
    return check({name: value for name, value in data.items() if name != 'schema'})


def main(policy):
    return policy['subject'], policy['issuer_chain']


def transition(policy):
    return policy['transition_subject'], policy['transition_issuer_chain']


def same(left, right):
    """Equal publisher and issuer chain; a chain compares by its names, not its spacing."""
    def key(pair):
        subject, issuers = pair
        try:
            issuers = chain(issuers)
        except ValueError:
            issuers = issuers.strip()
        return subject.strip(), issuers
    return key(left) == key(right)


def check_previous(current, previous, previous_build=None):
    """Refuse a publisher or issuer-chain change that is not a complete two-release transition.

    `previous` is the newest beta's recorded policy (None: not recorded yet, or
    no beta). A build without a policy, or after one, has nothing to refresh.
    """
    if previous is None or not all(main(previous)) or not all(main(current)):
        return
    if same(main(current), main(previous)):
        return
    which = f'build {previous_build}' if previous_build is not None else 'the previous beta'
    missing = []
    if not same(transition(previous), main(current)):
        missing.append(f'{which} (the last outgoing release) does not name this publisher and issuer '
                       'chain in OKILUM_WINDOWS_SIGN_TRANSITION_*')
    if not same(transition(current), main(previous)):
        missing.append(f'this build (the first incoming release) must set OKILUM_WINDOWS_SIGN_TRANSITION_* '
                       f'to the publisher and issuer chain of {which}')
    if missing:
        raise ValueError('Authenticode publisher or issuer chain changed without a transition: '
                         + '; '.join(missing) + f' ({README})')
