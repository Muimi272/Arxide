"""Deterministic fixture builder for the Arxide TF-IDF + SVM phase-0 spike.

Run with the pinned reference interpreter:

    <refenv>\\Scripts\\python.exe tools/reference/make_fixture.py

Writes, under tests/fixtures/tfidf/:

    corpus.jsonl            every 100th paper of the phase-0 30k corpus
    english_stop_words.txt  sklearn ENGLISH_STOP_WORDS, sorted ascending
    params.json             vectorizer + LinearSVC parameters
    tags.json               9 keyword "tags" queries + 4 single-paper "pid" queries

Optionally also writes a tags file for a larger corpus, using the same rules
and the same single-paper queries (the fixture corpus is a subset of the
phase-0 30k corpus, so those paper ids exist in both):

    --extra-corpus <corpus.jsonl> --extra-tags <tags.json> [--extra-cap N]

Everything is derived from file order only; no randomness, no hash-order
dependence, so re-running reproduces the fixture byte for byte.
"""

import argparse
import json
import os

from sklearn.feature_extraction.text import ENGLISH_STOP_WORDS

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_CORPUS = os.path.join(
    os.environ.get("TEMP", r"C:\Users\lenovo\AppData\Local\Temp"),
    "arxide-phase0",
    "data",
    "corpus-30k.jsonl",
)
DEFAULT_OUT_DIR = os.path.join(REPO_ROOT, "tests", "fixtures", "tfidf")

STRIDE = 100
TAG_CAP = 40

# (query name, keyword matched against the lowercased title)
TAG_RULES = (
    ("tag_llm", "llm"),
    ("tag_agent", "agent"),
    ("tag_language_model", "language model"),
    ("tag_video", "video"),
    ("tag_robot", "robot"),
    ("tag_graph", "graph"),
    ("tag_transformer", "transformer"),
    ("tag_diffusion", "diffusion"),
    ("tag_segmentation", "segmentation"),
)

# fixture documents used as single-paper ("pid") queries
PID_FIXTURE_INDICES = (10, 90, 170, 250)

PARAMS = {
    "input": "content",
    "encoding": "utf-8",
    "decode_error": "replace",
    "strip_accents": "unicode",
    "lowercase": True,
    "analyzer": "word",
    "stop_words": "english",
    "token_pattern": r"(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b",
    "ngram_range": [1, 2],
    "max_features": 20000,
    "norm": "l2",
    "use_idf": True,
    "smooth_idf": True,
    "sublinear_tf": True,
    "max_df": 0.1,
    "min_df": 5,
    "svm_c": 0.01,
    "class_weight": "balanced",
    "fit_intercept": True,
    "intercept_scaling": 1,
    "penalty": "l2",
    "loss": "squared_hinge",
    "dual": True,
    "max_iter": 10000,
    "tol": 1e-6,
    "random_state": 0,
    "score_display_factor": 100,
}


def read_raw_lines(path):
    with open(path, "r", encoding="utf-8", newline="") as fh:
        return [line.rstrip("\r\n") for line in fh if line.strip()]


def paper_pid(paper):
    """Upstream keys the papers db by the version-less arXiv id (`_id`)."""
    return paper["id"]


def build_tags(papers, cap, pid_queries):
    queries = []
    for name, keyword in TAG_RULES:
        positives = []
        for paper in papers:
            if keyword in paper["title"].lower():
                positives.append(paper_pid(paper))
                if len(positives) >= cap:
                    break
        if not positives:
            raise SystemExit("tag rule %r matched no paper" % (name,))
        queries.append({"name": name, "kind": "tags", "positives": positives})
    queries.extend(pid_queries)
    return queries


def write_json(path, obj):
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(obj, fh, indent=2, sort_keys=False)
        fh.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", default=DEFAULT_CORPUS)
    parser.add_argument("--out-dir", default=DEFAULT_OUT_DIR)
    parser.add_argument("--stride", type=int, default=STRIDE)
    parser.add_argument("--cap", type=int, default=TAG_CAP)
    parser.add_argument("--extra-corpus", default=None)
    parser.add_argument("--extra-tags", default=None)
    parser.add_argument("--extra-cap", type=int, default=1500)
    args = parser.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)

    raw = read_raw_lines(args.corpus)
    fixture_lines = raw[:: args.stride]
    fixture_papers = [json.loads(line) for line in fixture_lines]

    corpus_path = os.path.join(args.out_dir, "corpus.jsonl")
    with open(corpus_path, "w", encoding="utf-8", newline="\n") as fh:
        for line in fixture_lines:
            fh.write(line)
            fh.write("\n")

    stop_words_path = os.path.join(args.out_dir, "english_stop_words.txt")
    with open(stop_words_path, "w", encoding="utf-8", newline="\n") as fh:
        for word in sorted(ENGLISH_STOP_WORDS):
            fh.write(word)
            fh.write("\n")

    write_json(os.path.join(args.out_dir, "params.json"), PARAMS)

    pid_queries = []
    for index in PID_FIXTURE_INDICES:
        pid = paper_pid(fixture_papers[index])
        pid_queries.append({"name": "pid_" + pid, "kind": "pid", "positives": [pid]})

    tags = build_tags(fixture_papers, args.cap, pid_queries)
    write_json(os.path.join(args.out_dir, "tags.json"), tags)

    print("fixture papers: %d" % len(fixture_papers))
    print("stop words: %d" % len(ENGLISH_STOP_WORDS))
    for query in tags:
        print("  %-24s %-5s positives=%d" % (query["name"], query["kind"], len(query["positives"])))

    if args.extra_corpus and args.extra_tags:
        extra_papers = [json.loads(line) for line in read_raw_lines(args.extra_corpus)]
        extra = build_tags(extra_papers, args.extra_cap, pid_queries)
        write_json(args.extra_tags, extra)
        print("extra tags written: %s (%d papers)" % (args.extra_tags, len(extra_papers)))
        for query in extra:
            print("  %-24s %-5s positives=%d" % (query["name"], query["kind"], len(query["positives"])))


if __name__ == "__main__":
    main()
