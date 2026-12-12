"""Java source and expected results shared by comment products."""
import json
import shutil
from product_support import JavaProductHarness, ROOT, FIX


class JavaCommentsHarness(JavaProductHarness):
    def prepare_comments(self):
        shutil.rmtree(self.project / 'src')
        target = self.project / 'src/fixture/comments'
        target.mkdir(parents=True)
        fixture = FIX / 'comment-indexing'
        if not fixture.exists():
            fixture = ROOT / 'lang-java-adaptor/fixtures/comment-indexing'
        shutil.copy2(fixture / 'Comments.java', target / 'Comments.java')
        self.expected = json.loads((fixture / 'expected.json').read_text())
        return self.cli('index', 'build', '--full', timeout=180)[1]['revision']
