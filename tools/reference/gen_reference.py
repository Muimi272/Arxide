"""Generate the pinned scikit-learn reference for the Arxide TF-IDF + SVM spike.

Run with the pinned reference interpreter (CPython 3.9.13 / numpy 1.21.4 /
scikit-learn 1.0.1 / scipy 1.7.3):

    <refenv>\\Scripts\\python.exe tools/reference/gen_reference.py \
        --corpus tests/fixtures/tfidf/corpus.jsonl \
        --tags tests/fixtures/tfidf/tags.json \
        --params tests/fixtures/tfidf/params.json \
        --out tests/fixtures/tfidf/reference.json

Corpus text is built exactly like upstream `compute.py`
(`' '.join([title, summary, ' '.join(author names)])`), the vectorizer is fit on
all documents and all documents are transformed, and the SVM is trained exactly
like upstream `serve.py` (`LinearSVC(class_weight='balanced', max_iter=10000,
tol=1e-6, C=svm_c, random_state=0)` on the float32-cast matrix, y = 1.0 for
positives and 0.0 otherwise).

The dump contains everything the Rust spike has to reproduce: versions, params,
pid order, vocabulary, idf, per-document nonzero (index, value) pairs and row L2
norms of the float64 transform result, and per query the positives, the
`decision_function` scores of all documents, the top-20 pids, `n_iter_`, the
intercept and the 40 highest / 20 lowest weight terms.
"""

import argparse
import json
import os
import platform

import numpy as np
import scipy
import sklearn
from sklearn.feature_extraction.text import TfidfVectorizer
from sklearn.svm import LinearSVC

TOP_K = 20
N_TOP_TERMS = 40
N_BOTTOM_TERMS = 20


class _ReversedStr(object):
    """Sort helper: orders strings descending while the score stays ascending."""

    __slots__ = ("value",)

    def __init__(self, value):
        self.value = value

    def __lt__(self, other):
        return self.value > other.value

    def __eq__(self, other):
        return self.value == other.value


def read_papers(path):
    papers = []
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                papers.append(json.loads(line))
    return papers


def build_vectorizer(params):
    return TfidfVectorizer(
        input=params["input"],
        encoding=params["encoding"],
        decode_error=params["decode_error"],
        strip_accents=params["strip_accents"],
        lowercase=params["lowercase"],
        analyzer=params["analyzer"],
        stop_words=params["stop_words"],
        token_pattern=params["token_pattern"],
        ngram_range=tuple(params["ngram_range"]),
        max_features=params["max_features"],
        norm=params["norm"],
        use_idf=params["use_idf"],
        smooth_idf=params["smooth_idf"],
        sublinear_tf=params["sublinear_tf"],
        max_df=params["max_df"],
        min_df=params["min_df"],
    )


def build_classifier(params):
    return LinearSVC(
        C=params["svm_c"],
        class_weight=params["class_weight"],
        fit_intercept=params["fit_intercept"],
        intercept_scaling=params["intercept_scaling"],
        penalty=params["penalty"],
        loss=params["loss"],
        dual=params["dual"],
        max_iter=params["max_iter"],
        tol=params["tol"],
        random_state=params["random_state"],
        verbose=False,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--tags", required=True)
    parser.add_argument("--params", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    with open(args.params, "r", encoding="utf-8") as fh:
        params = json.load(fh)
    with open(args.tags, "r", encoding="utf-8") as fh:
        tags = json.load(fh)

    papers = read_papers(args.corpus)
    pids = [p["id"] for p in papers]
    ptoi = {pid: i for i, pid in enumerate(pids)}
    docs = [" ".join([p["title"], p["summary"], " ".join(p["authors"])]) for p in papers]
    n_docs = len(docs)

    vec = build_vectorizer(params)
    vec.fit(docs)
    x64 = vec.transform(docs).tocsr()
    x64.sort_indices()

    vocabulary = vec.vocabulary_
    idf = np.asarray(vec.idf_, dtype=np.float64)
    n_features = len(vocabulary)
    print("docs=%d features=%d nnz=%d" % (n_docs, n_features, x64.nnz))

    # upstream casts the stored matrix to float32 and trains on that
    x32 = x64.astype(np.float32)

    doc_entries = []
    indptr = x64.indptr
    indices = x64.indices
    data = x64.data
    for i in range(n_docs):
        lo, hi = indptr[i], indptr[i + 1]
        row = data[lo:hi]
        doc_entries.append(
            {
                "pid": pids[i],
                "indices": indices[lo:hi].tolist(),
                "values": row.tolist(),
                "norm": float(np.sqrt(np.dot(row, row))),
            }
        )

    ivocab = {index: term for term, index in vocabulary.items()}
    vocab_out = {term: int(index) for term, index in sorted(vocabulary.items(), key=lambda kv: kv[1])}

    queries_out = []
    for query in tags:
        y = np.zeros(n_docs, dtype=np.float32)
        for pid in query["positives"]:
            y[ptoi[pid]] = 1.0
        clf = build_classifier(params)
        clf.fit(x32, y)
        scores = np.asarray(clf.decision_function(x32), dtype=np.float64).ravel()

        order = sorted(range(n_docs), key=lambda i: (-scores[i], i))
        order_pid_desc = sorted(range(n_docs), key=lambda i: (-scores[i], _ReversedStr(pids[i])))

        weights = np.asarray(clf.coef_[0], dtype=np.float64)
        sortix = np.argsort(-weights, kind="stable")
        top_terms = [
            {"word": ivocab[int(ix)], "weight": float(weights[int(ix)])}
            for ix in sortix[:N_TOP_TERMS]
        ]
        bottom_terms = [
            {"word": ivocab[int(ix)], "weight": float(weights[int(ix)])}
            for ix in sortix[-N_BOTTOM_TERMS:]
        ]

        queries_out.append(
            {
                "name": query["name"],
                "kind": query["kind"],
                "positives": list(query["positives"]),
                "n_iter": int(clf.n_iter_),
                "intercept": float(np.asarray(clf.intercept_).ravel()[0]),
                "scores": scores.tolist(),
                "top20": [pids[i] for i in order[:TOP_K]],
                "top20_pid_desc": [pids[i] for i in order_pid_desc[:TOP_K]],
                "top_terms": top_terms,
                "bottom_terms": bottom_terms,
            }
        )
        print(
            "  %-24s positives=%4d n_iter=%d top1=%s"
            % (query["name"], len(query["positives"]), int(clf.n_iter_), pids[order[0]])
        )

    reference = {
        "meta": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "sklearn": sklearn.__version__,
            "scipy": scipy.__version__,
            "corpus": os.path.basename(args.corpus),
            "params": params,
            "n_docs": n_docs,
            "n_features": n_features,
            "nnz": int(x64.nnz),
            "transform_dtype": "float64",
            "train_dtype": "float32",
            "tie_break": {
                "top20": "score descending, then pid order (document order) ascending",
                "top20_pid_desc": "score descending, then paper_id descending",
            },
            "bottom_terms_order": "ascending weight (sortix[-20:])",
        },
        "pids": pids,
        "vocabulary": vocab_out,
        "idf": idf.tolist(),
        "docs": doc_entries,
        "queries": queries_out,
    }

    out_dir = os.path.dirname(os.path.abspath(args.out))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(reference, fh)
        fh.write("\n")
    print("wrote %s (%.1f MiB)" % (args.out, os.path.getsize(args.out) / (1024.0 * 1024.0)))


if __name__ == "__main__":
    main()
