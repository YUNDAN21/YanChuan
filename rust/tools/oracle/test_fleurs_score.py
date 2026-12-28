import pytest
from fleurs_score import edit_distance, markdown, normalize, score


def test_normalize_matches_fleurs_language_units():
    assert normalize(" ＨＥＬＬＯ，World's １２！", "en") == ["hello", "world", "s", "12"]
    assert normalize(" ＡＢ、㍿。", "ja") == list("ab株式会社")
    assert normalize("一、二\t３", "zh") == list("一二3")


@pytest.mark.parametrize(
    ("reference", "hypothesis", "expected"),
    [
        ([], ["word"], 1),
        (["word"], [], 1),
        (list("kitten"), list("sitting"), 3),
        (["one", "two", "three"], ["two", "four", "three"], 2),
    ],
)
def test_edit_distance(reference, hypothesis, expected):
    assert edit_distance(reference, hypothesis) == expected


@pytest.fixture
def inputs():
    samples = [
        ("en", 7, "en/0000.wav", "A b c d", "a b x d", 2.0, 1.0),
        ("en", 8, "en/0001.wav", "a", "!", 6.0, 3.0),
        ("ja", 7, "ja/0000.wav", "か、き。", "かき", 4.0, 1.0),
    ]
    corpus = {"revision": "fixture", "samples": []}
    predictions = []
    for language, identity, path, reference, text, seconds, elapsed in samples:
        key = {"language": language, "id": identity, "path": f"data/samples/fleurs/{path}"}
        corpus["samples"].append({**key, "reference": reference})
        predictions.append({**key, "text": text, "seconds": seconds, "seconds_inference": elapsed})
    summary = {
        "corpus_revision": "fixture",
        "sample_count": 3,
        "device": "cpu",
        "threads": 4,
        "prepare_seconds": 0.1,
        "first_real_inference_seconds": 0.2,
    }
    return corpus, predictions, summary


def test_score_weights_reference_units_and_audio_duration(inputs):
    corpus, predictions, summary = inputs
    report = score(corpus, reversed(predictions), summary)
    english = report["languages"]["en"]
    assert english["metric"] == "WER"
    assert english["edits"] == 2
    assert english["reference_units"] == 5
    assert english["error_rate"] == pytest.approx(0.4)
    assert english["empty_outputs"] == 1
    assert english["median_seconds"] == 2
    assert english["p95_seconds"] == pytest.approx(2.9)
    assert english["rtf"] == pytest.approx(4 / 8)
    assert english["delta_percentage_points"] == pytest.approx(35.5988)
    japanese = report["languages"]["ja"]
    assert japanese["metric"] == "CER"
    assert japanese["p95_seconds"] == 1
    assert japanese["error_rate"] == 0
    assert report["rtf"] == pytest.approx(5 / 12)
    assert "Vulkan1" in markdown(report)


def test_score_rejects_incomplete_duplicate_or_mismatched_records(inputs):
    corpus, predictions, summary = inputs
    with pytest.raises(ValueError, match="missing predictions"):
        score(corpus, predictions[:-1], summary)
    with pytest.raises(ValueError, match="duplicate prediction"):
        score(corpus, [*predictions, predictions[0]], summary)
    with pytest.raises(ValueError, match="sample count"):
        score(corpus, predictions, {**summary, "sample_count": 4})
    with pytest.raises(ValueError, match="unexpected"):
        score(corpus, [{**predictions[0], "path": "wrong.wav"}, *predictions[1:]], summary)
