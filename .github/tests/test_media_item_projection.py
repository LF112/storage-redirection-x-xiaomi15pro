"""验证媒体查询补列、按可见行分页和调用方参数保留。"""

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from test_mount_metadata_scope import function_body


ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(shutil.which("javac") and shutil.which("java"), "requires JDK")
class MediaItemProjectionTest(unittest.TestCase):
    def test_projection_patch(self):
        self.run_fixture("""
    static void check(String path, String[] columns, boolean shouldPatch, boolean nested) {
        check(path, columns, shouldPatch, nested, 10124);
    }
    static void check(String path, String[] columns, boolean shouldPatch, boolean nested, int uid) {
        Object uri = new android.net.Uri(path);
        Object[] args = {uri, columns, null, null};
        Object[] raw = nested ? new Object[]{args} : new Object[]{new Object(), uri, columns, null, null};
        ProjectionPatch patch = ProjectionPatch.apply(raw, args, uid);
        assert (patch.visibleColumns != null) == shouldPatch : path + Arrays.toString(columns);
        assert (nested ? ((Object[]) raw[0])[1] : raw[2]) == args[1];
        if (shouldPatch) {
            assert patch.visibleColumns == columns;
            String[] expected = Arrays.copyOf(columns, columns.length + 1);
            expected[columns.length] = "_data";
            assert Arrays.equals(expected, (String[]) args[1]);
        } else {
            assert args[1] == columns;
        }
    }
    public static void main(String[] args) {
        String base = "content://media/external_primary/";
        for (boolean nested : new boolean[]{false, true}) {
            for (String collection : new String[]{"file", "downloads", "images/media", "audio/media", "video/media"}) {
                String item = base + collection + "/42?limit=1";
                check(item, new String[]{"_size", "is_pending"}, true, nested);
                check(item, new String[]{"is_pending", "_size"}, true, nested);
                check(item, new String[]{"_size", "_data"}, false, nested);
                check(item, new String[]{"COUNT(*)"}, false, nested);
                check(item, new String[]{"MAX(_size) AS largest"}, false, nested);
                check(item, null, false, nested);
                check(base + collection, new String[]{"_size"}, false, nested);
                check(base + collection, new String[]{"_id", "_size"}, true, nested);
                check(base + collection, new String[]{"COUNT(_id)"}, false, nested);
                check(base + collection, new String[]{"_display_name"}, true, nested, 10123);
                check(base + collection + "/", new String[]{"bucket_display_name", "relative_path"}, true, nested, 10123);
                check(base + collection, new String[]{"_data"}, false, nested, 10123);
                check(base + collection, new String[]{"COUNT(*)"}, false, nested, 10123);
            }
            for (String other : new String[]{"audio/albums/42", "audio/genres/42", "images%2Fmedia/42", "file/abc"}) {
                check(base + other, new String[]{"title"}, false, nested);
            }
            check("content://other/external/file/42", new String[]{"_size"}, false, nested);
        }
    }
""")

    def test_visible_page(self):
        # 运行真实的参数改写与游标扫描，只替代 Android 环境和原生路径判定。
        self.run_fixture("""
    static final String FILES = "content://media/external/file";
    static final String[] COLUMNS = {"_id", "_data"};

    static QueryPage defer(String path, String[] columns, int uid, Bundle query, boolean nested) {
        Object[] args = {new android.net.Uri(path), columns, query, null};
        Object[] raw = nested ? new Object[]{args} : new Object[]{new Object(), args[0], columns, query, null};
        Bundle original = new Bundle(query);
        ProjectionPatch.apply(raw, args, uid);
        QueryPage page = QueryPage.defer(raw, args, uid);
        assert original.equals(query);
        assert (nested ? ((Object[]) raw[0])[2] : raw[3]) == args[2];
        if (page == QueryPage.ALL) {
            assert query == args[2];
        } else {
            assert query != args[2];
            assert java.util.Map.of("sort", "_id DESC").equals(args[2]);
        }
        return page;
    }

    static void checkPage(Bundle query, int offset, int limit, int expectedCount) {
        for (boolean nested : new boolean[]{true, false}) {
            String[] columns = nested ? COLUMNS : new String[]{"_id"};
            QueryPage page = defer(FILES, columns, 10123, query, nested);
            assert page.offset == offset && page.limit == limit;
            Cursor base = new Cursor();
            FilteringCursor view = (FilteringCursor)
                FilteringCursor.wrap(base, 10123, nested ? null : columns, false, null, page);
            assert base.getPosition() == -1;
            assert view.rows.length == expectedCount;
            for (int i = 0; i < expectedCount; i++) {
                assert view.rows[i] == 75 + (offset + i) * 2;
            }
            if (expectedCount == limit) assert base.lastRead == view.rows[limit - 1];
        }
    }

    public static void main(String[] args) {
        Bundle query = new Bundle();
        query.put("sort", "_id DESC");
        query.put(ContentResolver.QUERY_ARG_LIMIT, 1);
        checkPage(query, 0, 1, 1);
        query.put(ContentResolver.QUERY_ARG_LIMIT, 75);
        checkPage(query, 0, 75, 75);
        query.put(ContentResolver.QUERY_ARG_OFFSET, 75);
        checkPage(query, 75, 75, 3);
        query.put(ContentResolver.QUERY_ARG_OFFSET, 78);
        checkPage(query, 78, 75, 0);
        assert defer(FILES, COLUMNS, 10124, query, false) == QueryPage.ALL;
        assert defer(FILES + "/42", COLUMNS, 10123, query, false) == QueryPage.ALL;
        assert defer(FILES, new String[]{"COUNT(*)"}, 10123, query, false) == QueryPage.ALL;
        for (String group : new String[]{ContentResolver.QUERY_ARG_GROUP_COLUMNS,
                                        ContentResolver.QUERY_ARG_SQL_GROUP_BY}) {
            Bundle grouped = new Bundle(query);
            grouped.put(group, "bucket_id");
            assert defer(FILES, COLUMNS, 10123, grouped, false) == QueryPage.ALL;
        }
        query.remove(ContentResolver.QUERY_ARG_LIMIT);
        query.remove(ContentResolver.QUERY_ARG_OFFSET);
        query.put(ContentResolver.QUERY_ARG_SQL_LIMIT, "3");
        checkPage(query, 0, 3, 3);
        for (String sql : new String[]{"2, 3", "3 offset 2"}) {
            query.put(ContentResolver.QUERY_ARG_SQL_LIMIT, sql);
            checkPage(query, 2, 3, 3);
        }
        for (String sql : new String[]{"0", "-1", "2147483648", "3 OFFSET x"}) {
            query.put(ContentResolver.QUERY_ARG_SQL_LIMIT, sql);
            assert defer(FILES, COLUMNS, 10123, query, false) == QueryPage.ALL;
        }
    }

    // 前 75 条全部隐藏，之后可见与隐藏交错，共 78 条可见记录。
    static class Cursor {
        int position = -1;
        int lastRead = -1;
        int getCount() { return 75 + 78 * 2; }
        int getPosition() { return position; }
        void moveToPosition(int row) { position = row; }
        boolean moveToNext() { return ++position < getCount(); }
        String[] getColumnNames() { return COLUMNS; }
        String getString(int column) {
            assert column == 1;
            lastRead = position;
            return position < 75 || position % 2 == 0 ? "/hidden" : "/visible";
        }
        boolean isClosed() { return false; }
        void close() {}
    }
    static String cursorRowAction(String path, int uid, boolean allowMissing) {
        return path.equals("/hidden") ? "" : null;
    }
    static class ContentResolver {
        static final String QUERY_ARG_LIMIT = "limit";
        static final String QUERY_ARG_OFFSET = "offset";
        static final String QUERY_ARG_SQL_LIMIT = "sqlLimit";
        static final String QUERY_ARG_GROUP_COLUMNS = "group";
        static final String QUERY_ARG_SQL_GROUP_BY = "sqlGroup";
    }
    static int WRAP_TIMING_LOG_COUNT, WRAP_SLOW_TIMING_LOG_COUNT;
    static boolean shouldLog() { return false; }
    static void logCursor(Object... args) {}
    static void logFilter(Object... args) {}
    static void logQueryKeep(Object... args) {}
    static void logKeptRow(Object... args) {}
    static int recordQueryAccessPaths(Object... args) { return 0; }
    static long readId(Cursor base, int column) { return base.getPosition(); }

    // 本用例的投影总有路径列，且没有路径改写，不应走到以下分支。
    static final String HIDDEN_ROW_SENTINEL = "hidden";
    static boolean isAnyPublicMediaRootHidden(int uid) { throw new AssertionError(); }
    static Cursor wrapOpaqueAggregateIfHidden(Object... args) { throw new AssertionError(); }
    static String relativePathProbePath(Object... args) { throw new AssertionError(); }
    static String aggregateProbePath(Object... args) { throw new AssertionError(); }
    static String filterPath(Object... args) { throw new AssertionError(); }
    static boolean isHiddenPath(Object... args) { throw new AssertionError(); }
    static void verifyCursorRowAction(Object... args) { throw new AssertionError(); }
    static String relativePathFromStoragePath(Object... args) { throw new AssertionError(); }
    static String bucketIdFromStoragePath(Object... args) { throw new AssertionError(); }
    static String bucketIdFromRelativePath(Object... args) { throw new AssertionError(); }
    static void rememberBucketIdRewrite(Object... args) { throw new AssertionError(); }
    static String readString(Object... args) { throw new AssertionError(); }
""", paging=True)

    def run_fixture(self, body, paging=False):
        source = (ROOT / "java_src/org/srx/hook/Hooker.java").read_text(encoding="utf8")

        def extract(signature):
            start = source.index(signature)
            return source[start:source.index("{", start)] + function_body(source, signature)

        fixture = """
import java.util.Arrays;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import android.os.Bundle;
public class ProjectionTest {
    static boolean hasMediaVisibilityRules(int callerUid) { return callerUid == 10123; }
"""
        fixture += body + extract("private static final class ProjectionPatch")
        fixture += extract("private static void replaceActualArg(")
        if paging:
            fixture += extract("private static final class QueryPage")
            cursor = source.index("private static final class FilteringCursor")
            fixture += "static class FilteringCursor extends Cursor {"
            fixture += source[source.index("{", cursor) + 1:source.index("static Cursor wrap(", cursor)]
            fixture += extract("static Cursor wrap(")
            fixture += extract("private static int[] appendVisibleRow(")
            fixture += extract("private static int findPathColumn(")
            fixture += extract("private static int findColumnIgnoreCase(")
            fixture += "}"
        fixture += "}"
        uri = """
package android.net;
public final class Uri {
    final java.net.URI value;
    public Uri(String uri) { value = java.net.URI.create(uri); }
    public String getEncodedPath() { return value.getRawPath(); }
    public String getAuthority() { return value.getAuthority(); }
}
"""
        bundle = """
package android.os;
public class Bundle extends java.util.HashMap<String, Object> {
    public Bundle() {}
    public Bundle(Bundle other) { super(other); }
    public int getInt(String key, int fallback) { return (int) getOrDefault(key, fallback); }
    public String getString(String key) { return (String) get(key); }
}
"""
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            (tmp / "Uri.java").write_text(uri, encoding="utf8")
            (tmp / "Bundle.java").write_text(bundle, encoding="utf8")
            (tmp / "SystemClock.java").write_text(
                "package android.os; public class SystemClock { public static long elapsedRealtime() { return 0; } }",
                encoding="utf8",
            )
            (tmp / "Log.java").write_text(
                "package android.util; public class Log { public static void i(String tag, String message) {} }",
                encoding="utf8",
            )
            (tmp / "ProjectionTest.java").write_text(fixture, encoding="utf8")
            subprocess.run(["javac", "-d", ".", "Uri.java", "Bundle.java", "SystemClock.java", "Log.java", "ProjectionTest.java"],
                           cwd=tmp, check=True, timeout=40)
            subprocess.run(["java", "-ea", "-cp", ".", "ProjectionTest"], cwd=tmp, check=True, timeout=20)
