"""Independent inventory of public commands."""
COMMANDS = ['daemon start', 'daemon status', 'daemon drain', 'daemon stop', 'daemon restart',
            'task status', 'task watch', 'task cancel',
            'index build', 'index resume', 'index prepare', 'index activate', 'compare', 'doctor', 'resolve', 'search code', 'search comments', 'structure',
            'calls', 'call-sites', 'references', 'source', 'annotations', 'relations type',
            'relations callable', 'relations runtime', 'dispatch', 'trace', 'overview',
            'search text', 'query pipeline', 'query batch', 'report show', 'report compare', 'storage gc', 'storage recover']


def short_ref(entity):
    import hashlib
    return '@' + hashlib.sha256(entity.encode()).hexdigest()[:8]
