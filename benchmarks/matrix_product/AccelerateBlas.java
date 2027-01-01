import com.github.fommil.netlib.F2jBLAS;
import com.sun.jna.Library;
import com.sun.jna.Native;

/** Multiplies with Apple's library. Hail 2 has no BLAS for ARM Macs, and falls back to one in Java. */
public class AccelerateBlas extends F2jBLAS {
    interface Accelerate extends Library {
        void cblas_dgemm(int order, int transA, int transB, int m, int n, int k, double alpha,
            double[] a, int lda, double[] b, int ldb, double beta, double[] c, int ldc);
    }

    private static final Accelerate LIBRARY = Native.load("Accelerate", Accelerate.class);
    private static final int COLUMN_MAJOR = 102;

    private static int transpose(String flag) {
        return flag.equalsIgnoreCase("N") ? 111 : 112;
    }

    @Override
    public void dgemm(String transA, String transB, int m, int n, int k, double alpha,
            double[] a, int lda, double[] b, int ldb, double beta, double[] c, int ldc) {
        LIBRARY.cblas_dgemm(COLUMN_MAJOR, transpose(transA), transpose(transB), m, n, k, alpha,
            a, lda, b, ldb, beta, c, ldc);
    }

    @Override
    public void dgemm(String transA, String transB, int m, int n, int k, double alpha,
            double[] a, int aOffset, int lda, double[] b, int bOffset, int ldb, double beta,
            double[] c, int cOffset, int ldc) {
        if (aOffset != 0 || bOffset != 0 || cOffset != 0) {
            throw new UnsupportedOperationException("an offset");
        }
        dgemm(transA, transB, m, n, k, alpha, a, lda, b, ldb, beta, c, ldc);
    }
}
