// Reference corpus for the scan UDF's text rendering (rule S11): how neo4j-java-driver 5.28 writes values with
// Value.toString(), the rule the prototype's Java UDF used for VARCHAR columns.
//
//   java -cp neo4j-java-driver-all-5.28.5.jar tests/e2e/JavaText.java > crates/neo4j-vs-bolt/tests/fixtures/java_text.tsv
//
// Run it on Java 19 or later: Double.toString then gives the shortest digits (JDK-4511638). Exasol's JVM
// is older and sometimes gives more digits; the scan UDF follows the newer rule (see the P3 deviations).
// Each line: kind TAB input TAB text. Inputs are exact (doubles as raw bits in hex), so the Rust test can
// rebuild every value. Text escapes backslash, tab and newline as \\, \t and \n.
import java.time.*;
import java.util.*;
import org.neo4j.driver.Values;
import org.neo4j.driver.internal.util.Iterables;
import org.neo4j.driver.internal.value.MapValue;
import org.neo4j.driver.Value;

class JavaText {
  static final Random R = new Random(20261217L);

  static String esc(String s) {
    return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n");
  }

  static void out(String kind, String input, String text) {
    System.out.println(kind + "\t" + input + "\t" + esc(text));
  }

  static double randomDouble() {
    switch (R.nextInt(6)) {
      case 0: return Double.longBitsToDouble(R.nextLong());
      case 1: return (R.nextDouble() - 0.5) * Math.pow(10, R.nextInt(40) - 20);
      case 2: return Math.round(R.nextDouble() * 1e6) / Math.pow(10, R.nextInt(8));
      case 3: return Double.longBitsToDouble(R.nextLong() & 0x000FFFFFFFFFFFFFL); // subnormal
      case 4: return (double) (R.nextLong() >> R.nextInt(64));
      default: return Math.scalb(1.0 + R.nextInt(1000) / 1000.0, R.nextInt(2100) - 1075);
    }
  }

  public static void main(String[] args) {
    double[] fixed = {0.0, -0.0, 1.0, -1.0, 0.001, 0.00099, 1e7, 9999999.999999998, 1e-3, 1e-4, 4.9e-324,
        Double.MIN_NORMAL, Double.MAX_VALUE, Double.NaN, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY,
        8.41e21, 2.82879384806159e17, 1e23, 2e-322, 0.1 + 0.2, 100.0, 1234567.0, 12345678.9, 5e-324 * 3};
    for (double d : fixed) out("double", Long.toHexString(Double.doubleToRawLongBits(d)), Double.toString(d));
    // Powers of two and their neighbours: where the rounding interval is lopsided, the closest decimal of
    // the shortest length may not read back.
    for (int k = -1074; k <= 1023; k++) {
      double p = Math.scalb(1.0, k);
      for (double d : new double[] {p, Math.nextUp(p), Math.nextDown(p)})
        out("double", Long.toHexString(Double.doubleToRawLongBits(d)), Double.toString(d));
    }
    for (int i = 0; i < 20000; i++) {
      double d = randomDouble();
      out("double", Long.toHexString(Double.doubleToRawLongBits(d)), Double.toString(d));
    }

    byte[][] bytes = {{}, {0}, {1, 15, 16, 127}, {-1, -128, -16, -17}, {(byte) 0xab, 0x0c}};
    for (byte[] b : bytes) {
      StringBuilder hex = new StringBuilder();
      for (byte x : b) hex.append(String.format("%02x", x));
      out("bytes", hex.toString(), Values.value(b).toString());
    }

    long[][] durations = {{0, 0, 0, 0}, {14, 3, 14706, 500000000}, {0, 0, -2, 500000000}, {0, 0, -1, 1},
        {0, 0, -1, 0}, {-3, -4, -5, 999999999}, {1, 2, 3, 4}, {0, 0, 0, 1}, {0, 0, 5, 0}};
    for (long[] d : durations) out("duration", d[0] + " " + d[1] + " " + d[2] + " " + d[3],
        Values.isoDuration(d[0], d[1], d[2], (int) d[3]).toString());
    for (int i = 0; i < 300; i++) {
      long m = R.nextInt(41) - 20, dd = R.nextInt(81) - 40, s = R.nextLong() % 100000000L;
      int n = R.nextInt(3) == 0 ? 0 : R.nextInt(1000000000);
      out("duration", m + " " + dd + " " + s + " " + n, Values.isoDuration(m, dd, s, n).toString());
    }

    for (int i = 0; i < 300; i++) {
      int srid = new int[] {7203, 4326, 9157, 4979}[R.nextInt(4)];
      double x = randomDouble(), y = randomDouble(), z = randomDouble();
      String bx = Long.toHexString(Double.doubleToRawLongBits(x)), by = Long.toHexString(Double.doubleToRawLongBits(y));
      if (srid == 7203 || srid == 4326) out("point", srid + " " + bx + " " + by, Values.point(srid, x, y).toString());
      else out("point", srid + " " + bx + " " + by + " " + Long.toHexString(Double.doubleToRawLongBits(z)),
          Values.point(srid, x, y, z).toString());
    }

    long[] days = {0, -1, 19724, -719528, -719529, -719893, 2932896, 2932897, -365243219162L, 365241780471L};
    for (long d : days) out("date", Long.toString(d), Values.value(LocalDate.ofEpochDay(d)).toString());
    for (int i = 0; i < 300; i++) {
      long d = R.nextLong() % 4000000L;
      out("date", Long.toString(d), Values.value(LocalDate.ofEpochDay(d)).toString());
    }
    for (int i = 0; i < 300; i++) {
      long nod = Math.floorMod(R.nextLong(), 86400L * 1000000000L);
      switch (R.nextInt(4)) {
        case 0: nod -= nod % 1000000000L; break;
        case 1: nod -= nod % 1000000L; break;
        case 2: nod -= nod % 60000000000L; break;
        default: break;
      }
      out("localtime", Long.toString(nod), Values.value(LocalTime.ofNanoOfDay(nod)).toString());
      int off = (R.nextInt(37) - 18) * 3600 + (R.nextInt(4) == 0 ? R.nextInt(4) * 900 : 0) + (R.nextInt(10) == 0 ? 7 : 0);
      if (R.nextInt(5) == 0) off = 0;
      if (Math.abs(off) > 18 * 3600) off = 0;
      out("time", nod + " " + off, Values.value(OffsetTime.of(LocalTime.ofNanoOfDay(nod), ZoneOffset.ofTotalSeconds(off))).toString());
      long sec = R.nextLong() % 100000000000L;
      LocalDateTime ldt = LocalDateTime.ofEpochSecond(sec, (int) (nod % 1000000000L), ZoneOffset.UTC);
      out("localdatetime", sec + " " + (nod % 1000000000L), Values.value(ldt).toString());
      out("datetime", sec + " " + (nod % 1000000000L) + " " + off,
          Values.value(ZonedDateTime.of(ldt, ZoneOffset.ofTotalSeconds(off))).toString());
    }
    String[] zones = {"Europe/Berlin", "America/New_York", "Asia/Kolkata", "UTC", "Australia/Lord_Howe"};
    for (int i = 0; i < 100; i++) {
      String zone = zones[R.nextInt(zones.length)];
      long sec = R.nextLong() % 4000000000L;
      LocalDateTime ldt = LocalDateTime.ofEpochSecond(sec, 0, ZoneOffset.UTC);
      ZonedDateTime z = ZonedDateTime.ofLocal(ldt, ZoneId.of(zone), null);
      // Input: the wall-clock time and the offset Java chose, so the test checks the layout only.
      out("zoned", sec + " " + z.getOffset().getTotalSeconds() + " " + zone, Values.value(z).toString());
    }

    // Maps: the driver unpacks into Iterables.newHashMapWithSize(n) (a HashMap), so the text follows its buckets.
    String[] pool = {"a", "b", "z", "m", "name", "key", "iri", "zeta", "alpha", "id", "x", "y", "label", "type",
        "value", "count", "since", "weight", "aa", "Ab", "BB", "é", "k1", "k2", "k10", "first_name", "Name"};
    for (int i = 0; i < 400; i++) {
      List<String> keys = new ArrayList<>(Arrays.asList(pool));
      Collections.shuffle(keys, R);
      int n = R.nextInt(14);
      keys = keys.subList(0, n);
      // Drop maps with two keys in one bucket: their order depends on the order Neo4j sent them in.
      Map<String, Value> m = Iterables.newHashMapWithSize(n);
      for (int k = 0; k < n; k++) m.put(keys.get(k), Values.value(k));
      Set<Integer> buckets = new HashSet<>();
      int table = Integer.highestOneBit(Math.max(1, cap(n) - 1)) << 1;
      if (cap(n) <= 1) table = 1;
      boolean clash = false;
      for (String k : keys) {
        int h = k.hashCode();
        if (!buckets.add((h ^ (h >>> 16)) & (table - 1))) clash = true;
      }
      if (clash) continue;
      out("map", String.join(" ", keys), new MapValue(m).toString());
    }
  }

  static int cap(int n) {
    return n < 3 ? n + 1 : (int) ((float) n / 0.75f + 1.0f);
  }
}
